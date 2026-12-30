//! Moving the recordings to another place: what is copied, what is refused, and what is left when
//! it is interrupted or fails. Everything happens in temporary folders.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use tmee_store::relocate::{Entry, Failure, Plan, Refusal, SPARE, Step, free_space, plan, plan_with, run};

const MIB: usize = 1 << 20;

/// Everything below `root`: a folder as `None`, a file with what is in it.
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, at: &Path, into: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let below = path.strip_prefix(root).unwrap().to_owned();
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                into.insert(below, None);
                walk(root, &path, into);
            } else {
                into.insert(below, Some(fs::read(&path).unwrap_or_default()));
            }
        }
    }
    let mut all = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut all);
    }
    all
}

fn names(root: &Path) -> Vec<String> {
    tree(root).into_keys().map(|p| p.to_string_lossy().into_owned()).collect()
}

fn put(root: &Path, path: &str, bytes: &[u8]) {
    let at = root.join(path);
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    fs::write(at, bytes).unwrap();
}

/// Bytes that are different in every megabyte, so that a piece in the wrong place is noticed.
fn sound(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251 + i / 4096) as u8).collect()
}

const ONE: &str = "meetings/m1/system.m4a";

/// A media root with three meetings: one with a long recording, one with a folder of its own
/// inside, one that has no file yet. The new place is next to it and not there yet.
fn recordings(dir: &Path) -> (PathBuf, PathBuf) {
    let old = dir.join("old");
    put(&old, "meetings/m1/meeting.json", br#"{"title":"One"}"#);
    put(&old, "meetings/m1/mic.m4a", &sound(5000));
    put(&old, ONE, &sound(3 * MIB + 17));
    put(&old, "meetings/m2/extra/notes.txt", b"kept too");
    put(&old, "meetings/m2/meeting.json", br#"{"title":"Two"}"#);
    put(&old, "meetings/m2/system.m4a", &sound(70_000));
    fs::create_dir_all(old.join("meetings/m3")).unwrap();
    (old.canonicalize().unwrap(), dir.canonicalize().unwrap().join("new"))
}

fn paths(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.path.to_str().unwrap()).collect()
}

fn go(_: Step) -> bool {
    true
}

fn planned(old: &Path, new: &Path) -> Plan {
    plan(old, new).unwrap_or_else(|e| panic!("{e:?}"))
}

/// Carries the plan out and stops at the step with this number, counted from 1.
fn stop_at(plan: &Plan, step: usize) -> Result<(), Failure> {
    let mut seen = 0;
    run(plan, &mut |_| {
        seen += 1;
        seen != step
    })
}

#[test]
fn the_recordings_are_copied_compared_and_left_where_they_were() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);

    let plan = planned(&old, &new);
    assert_eq!((plan.from.as_path(), plan.to.as_path()), (old.as_path(), new.as_path()));
    assert_eq!(
        paths(&plan.copy),
        ["meetings/m1/meeting.json", "meetings/m1/mic.m4a", ONE, "meetings/m2/extra/notes.txt", "meetings/m2/meeting.json", "meetings/m2/system.m4a"]
    );
    assert_eq!(plan.copy[2], Entry { path: ONE.into(), bytes: (3 * MIB + 17) as u64 });
    assert!(plan.there.is_empty());
    assert_eq!(plan.folders, ["meetings", "meetings/m1", "meetings/m2", "meetings/m2/extra", "meetings/m3"].map(PathBuf::from));
    assert_eq!((plan.meetings, plan.left_out), (3, 0));
    let bytes = (15 + 5000 + 3 * MIB + 17 + 8 + 15 + 70_000) as u64;
    assert_eq!((plan.bytes(), plan.compared()), (bytes, bytes));
    assert!(!new.exists(), "planning writes nothing");

    let mut steps = Vec::new();
    run(&plan, &mut |step| {
        steps.push(step);
        true
    })
    .unwrap();
    assert_eq!(tree(&new), before, "the same at the new place, with nothing left of the copying");
    assert_eq!(tree(&old), before, "and the old place as it was");
    // Told in pieces, so that a long recording shows that it moves: first all is copied, then all compared.
    let comparing = steps.iter().position(|s| *s == Step::Comparing).unwrap();
    let (copied, compared) = (&steps[..comparing], &steps[comparing + 1..]);
    assert!(copied.iter().all(|s| matches!(s, Step::Copied(_))) && compared.iter().all(|s| matches!(s, Step::Compared(_))));
    assert_eq!(copied[2..6], [Step::Copied(MIB as u64), Step::Copied(MIB as u64), Step::Copied(MIB as u64), Step::Copied(17)]);
    let sum = |steps: &[Step]| steps.iter().map(|s| if let Step::Copied(n) | Step::Compared(n) = s { *n } else { 0 }).sum::<u64>();
    assert_eq!((sum(copied), sum(compared)), (bytes, bytes));

    // Once more to the same place: what is there is compared, and only what the database
    // writes again and again is written.
    let again = planned(&old, &new);
    assert_eq!(paths(&again.copy), ["meetings/m1/meeting.json", "meetings/m2/meeting.json"]);
    assert_eq!(paths(&again.there), ["meetings/m1/mic.m4a", ONE, "meetings/m2/extra/notes.txt", "meetings/m2/system.m4a"]);
    assert_eq!((again.bytes(), again.compared()), (30, bytes));
    run(&again, &mut go).unwrap();
    assert_eq!((tree(&new), tree(&old)), (before.clone(), before));
}

#[test]
fn a_new_place_that_is_the_old_one_or_inside_it_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (old, _) = recordings(dir.path());
    let before = tree(&old);
    for new in [old.clone(), old.join("copy"), old.join("meetings/m1/deeper/still"), dir.path().join("old/../old"), dir.path().join("./old/meetings")] {
        assert!(matches!(plan(&old, &new), Err(Refusal::SamePlace)), "{}", new.display());
    }
    // Another name for the old place is the old place.
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&old, &link).unwrap();
    assert!(matches!(plan(&old, &link), Err(Refusal::SamePlace)));
    assert!(matches!(plan(&old, &link.join("inside")), Err(Refusal::SamePlace)));
    assert!(matches!(plan(&link, &old), Err(Refusal::SamePlace)));
    assert_eq!(tree(&old), before);
    // Around the old place is another place: its folders are not the old one's.
    let around = planned(&old, dir.path());
    assert_eq!(around.to, dir.path().canonicalize().unwrap());
    // A place that only starts with the same letters is another place too.
    assert!(plan(&old, &dir.path().join("older")).is_ok());
}

/// A new place that is the old one under a name no link resolving shows. A move there would
/// "succeed" and then call the only copy of the recordings one that may be removed.
#[test]
fn a_new_place_whose_folders_are_the_old_ones_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    // Its folder of meetings is a link to the old one.
    fs::create_dir_all(&new).unwrap();
    std::os::unix::fs::symlink(old.join("meetings"), new.join("meetings")).unwrap();
    assert!(matches!(plan(&old, &new), Err(Refusal::SamePlace)));
    // The folder of one meeting is.
    let other = dir.path().join("other");
    fs::create_dir_all(other.join("meetings")).unwrap();
    std::os::unix::fs::symlink(old.join("meetings/m2"), other.join("meetings/m2")).unwrap();
    assert!(plan(&old, &other).is_err());
    assert_eq!(tree(&old), before);
}

/// macOS shows the startup disk's data a second time below /System/Volumes/Data, and resolving
/// links does not make the two names one.
#[cfg(target_os = "macos")]
#[test]
fn the_old_place_under_its_name_on_the_data_volume_is_refused() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
    let Ok(dir) = tempfile::tempdir_in(&home) else { return };
    let (old, _) = recordings(dir.path());
    let data = Path::new("/System/Volumes/Data").join(old.canonicalize().unwrap().strip_prefix("/").unwrap());
    if !data.join(ONE).is_file() {
        return;
    }
    let before = tree(&old);
    for new in [data.clone(), data.join("inside")] {
        assert!(matches!(plan(&old, &new), Err(Refusal::SamePlace)), "{}", new.display());
    }
    assert_eq!(tree(&old), before);
}

#[test]
fn a_new_place_that_cannot_hold_the_recordings_is_refused_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());

    // Not a folder.
    let file = dir.path().join("a file");
    fs::write(&file, b"x").unwrap();
    assert!(matches!(plan(&old, &file), Err(Refusal::Unusable { path, .. }) if path == file.canonicalize().unwrap()));

    // Somebody else's recording under the name of one of ours: never written over.
    put(&new, ONE, b"another recording");
    let before = tree(&new);
    assert!(matches!(plan(&old, &new), Err(Refusal::Conflict(path)) if path == new.join(ONE)));
    assert_eq!(tree(&new), before);
    fs::remove_dir_all(&new).unwrap();

    // A folder where a file goes, and a file where a folder goes.
    fs::create_dir_all(new.join(ONE)).unwrap();
    assert!(matches!(plan(&old, &new), Err(Refusal::Conflict(path)) if path == new.join(ONE)));
    fs::remove_dir_all(&new).unwrap();
    put(&new, "meetings/m2", b"a file");
    assert!(matches!(plan(&old, &new), Err(Refusal::Conflict(path)) if path == new.join("meetings/m2")));
    fs::remove_dir_all(&new).unwrap();
    // Also for what the database writes again: a folder is not an older state of a file.
    fs::create_dir_all(new.join("meetings/m1/meeting.json")).unwrap();
    assert!(matches!(plan(&old, &new), Err(Refusal::Conflict(path)) if path == new.join("meetings/m1/meeting.json")));
    fs::remove_dir_all(&new).unwrap();

    // Not enough room: what is copied, and some to spare.
    let needed = planned(&old, &new).bytes();
    let room = |free: u64| plan_with(&old, &new, move |_| Ok(free));
    assert!(matches!(room(needed + SPARE - 1), Err(Refusal::NoSpace { needed: n, free }) if n == needed && free == needed + SPARE - 1));
    assert!(matches!(room(0), Err(Refusal::NoSpace { .. })));
    assert!(room(needed + SPARE).is_ok());
    assert!(room(u64::MAX).is_ok());
    // A disk that does not say how much room it has is not trusted with the recordings.
    assert!(matches!(plan_with(&old, &new, |_| Err(std::io::ErrorKind::PermissionDenied.into())), Err(Refusal::Unusable { path, .. }) if path == new));
    // The disk is asked about the new place, and only when something is to be copied.
    let asked = std::cell::RefCell::new(Vec::new());
    plan_with(&old, &new, |path| {
        asked.borrow_mut().push(path.to_owned());
        Ok(u64::MAX)
    })
    .unwrap();
    assert_eq!(*asked.borrow(), std::slice::from_ref(&new));
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert!(plan_with(&empty, &new, |_| panic!("nothing to copy")).is_ok());
    assert!(!new.exists(), "nothing was written by all this");
}

#[test]
fn the_room_of_a_disk_is_asked_where_the_new_place_will_be() {
    let dir = tempfile::tempdir().unwrap();
    let here = free_space(dir.path()).unwrap();
    assert!(here > 0);
    // A place that is not there yet is on the disk of what leads to it.
    let later = free_space(&dir.path().join("not/there/yet")).unwrap();
    assert!(later > 0 && later.abs_diff(here) < 1 << 30, "{later} and {here}");

    // In bytes: what `df` says of the same disk, give or take what was written meanwhile.
    let df = std::process::Command::new("df").arg("-kP").arg(dir.path()).output().unwrap();
    let said = String::from_utf8_lossy(&df.stdout).into_owned();
    let available = said.lines().nth(1).and_then(|line| line.split_whitespace().nth(3)).and_then(|kb| kb.parse::<u64>().ok());
    let available = available.unwrap_or_else(|| panic!("{said}")) * 1024;
    assert!(here.abs_diff(available) < 1 << 30, "{here} and {available}");
}

#[test]
fn an_old_place_that_cannot_be_read_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let closed = old.join("meetings/m2");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let refused = plan(&old, &new);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(&refused, Err(Refusal::Unreadable { path, .. }) if *path == closed), "{refused:?}");
    assert!(!new.exists());
}

#[test]
fn a_move_that_is_stopped_leaves_whole_files_only_and_goes_on_from_there() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    let plan = planned(&old, &new);

    // In the middle of the long recording: steps 1 and 2 are the two files before it.
    assert!(matches!(stop_at(&plan, 4), Err(Failure::Stopped)));
    assert_eq!(names(&new), ["meetings", "meetings/m1", "meetings/m1/meeting.json", "meetings/m1/mic.m4a", "meetings/m2", "meetings/m2/extra", "meetings/m3"]);
    assert_eq!(tree(&new)[Path::new("meetings/m1/mic.m4a")], before[Path::new("meetings/m1/mic.m4a")]);
    assert_eq!(tree(&old), before);

    // The next try does not copy again what is whole.
    let rest = planned(&old, &new);
    assert_eq!(paths(&rest.there), ["meetings/m1/mic.m4a"]);
    assert_eq!(paths(&rest.copy), ["meetings/m1/meeting.json", ONE, "meetings/m2/extra/notes.txt", "meetings/m2/meeting.json", "meetings/m2/system.m4a"]);

    // Stopped at the last piece of a file: that file has no name yet.
    assert!(matches!(stop_at(&rest, 5), Err(Failure::Stopped)));
    assert!(!new.join(ONE).exists() && names(&new).iter().all(|n| !n.contains("tmee-copy")));

    // Stopped before and while comparing: everything is there, and nothing is taken away.
    let copies = 1 + 4 + 1 + 1 + 1;
    assert!(matches!(stop_at(&rest, copies + 1), Err(Failure::Stopped)));
    assert_eq!(tree(&new), before);
    // While a copy of this run is compared, and while one from before is.
    for step in [2 + 1 + 1, 2 + 1 + 3] {
        assert!(matches!(stop_at(&planned(&old, &new), step), Err(Failure::Stopped)));
        assert_eq!(tree(&new), before, "step {step}");
    }

    run(&planned(&old, &new), &mut go).unwrap();
    assert_eq!((tree(&new), tree(&old)), (before.clone(), before));
}

#[test]
fn what_an_earlier_try_did_not_finish_is_cleared_away() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    // Tmee was killed while it copied: a piece of the long recording, and one next to a file
    // that was finished.
    put(&new, "meetings/m1/system.m4a.tmee-copy", &sound(MIB));
    put(&new, "meetings/m1/mic.m4a", &sound(5000));
    put(&new, "meetings/m1/mic.m4a.tmee-copy", b"a piece");
    let plan = planned(&old, &new);
    assert_eq!(paths(&plan.there), ["meetings/m1/mic.m4a"]);
    run(&plan, &mut go).unwrap();
    assert_eq!(tree(&new), before);

    // An old place that was a new place once: its unfinished pieces are nobody's recordings.
    put(&old, "meetings/m2/system.m4a.tmee-copy", b"a piece");
    let third = dir.path().canonicalize().unwrap().join("third");
    let plan = planned(&old, &third);
    assert_eq!((plan.left_out, plan.copy.len()), (1, 6));
    run(&plan, &mut go).unwrap();
    assert_eq!(tree(&third), before);
}

#[test]
fn a_new_place_that_goes_away_while_copying_fails_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    let plan = planned(&old, &new);
    // The disk is pulled out after the first file.
    let mut seen = 0;
    let failed = run(&plan, &mut |_| {
        seen += 1;
        if seen == 1 {
            fs::remove_dir_all(&new).unwrap();
        }
        true
    });
    assert!(matches!(&failed, Err(Failure::Write { path, .. }) if path.starts_with(&new)), "{failed:?}");
    assert_eq!(tree(&old), before);
    assert!(!new.exists(), "nothing is made again at a place that went away");
}

#[test]
fn a_new_place_that_cannot_be_written_fails_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    let open = |folder: &Path, mode: u32| fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();

    // The folder of a meeting is closed while the one before it is copied: steps 1 to 6 are the
    // three files of the first meeting.
    let closed = new.join("meetings/m2/extra");
    let mut seen = 0;
    let failed = run(&planned(&old, &new), &mut |_| {
        seen += 1;
        if seen == 6 {
            open(&closed, 0o555);
        }
        true
    });
    open(&closed, 0o755);
    assert!(matches!(&failed, Err(Failure::Write { path, .. }) if *path == closed.join("notes.txt")), "{failed:?}");
    assert_eq!(tree(&old), before);
    // What was copied before it failed is whole, and nothing else is there.
    assert_eq!(names(&new), ["meetings", "meetings/m1", "meetings/m1/meeting.json", "meetings/m1/mic.m4a", ONE, "meetings/m2", "meetings/m2/extra", "meetings/m3"]);
    assert_eq!(tree(&new)[Path::new(ONE)], before[Path::new(ONE)]);

    // A folder that cannot be made: nothing is copied at all.
    fs::remove_dir_all(&new).unwrap();
    let closed = new.join("meetings/m2");
    fs::create_dir_all(&closed).unwrap();
    open(&closed, 0o555);
    let failed = run(&planned(&old, &new), &mut go);
    open(&closed, 0o755);
    assert!(matches!(&failed, Err(Failure::Write { path, .. }) if *path == closed.join("extra")), "{failed:?}");
    assert_eq!(names(&new), ["meetings", "meetings/m1", "meetings/m2"]);

    // The whole new place closed.
    let shut = dir.path().canonicalize().unwrap().join("shut");
    fs::create_dir_all(&shut).unwrap();
    let plan = planned(&old, &shut);
    open(&shut, 0o555);
    let failed = run(&plan, &mut go);
    open(&shut, 0o755);
    assert!(matches!(&failed, Err(Failure::Write { path, .. }) if *path == shut.join("meetings")), "{failed:?}");
    assert_eq!(tree(&old), before);
}

#[test]
fn a_copy_that_is_not_the_same_as_the_original_fails_the_move_and_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);

    // One byte of the long recording changes on the disk after it was written.
    let spoil = |at: usize| {
        let mut bytes = fs::read(new.join(ONE)).unwrap();
        bytes[at] ^= 0x40;
        fs::write(new.join(ONE), bytes).unwrap();
    };
    for at in [0, MIB - 1, MIB, 3 * MIB + 16] {
        let failed = run(&planned(&old, &new), &mut |step| {
            if step == Step::Comparing {
                spoil(at);
            }
            true
        });
        assert!(matches!(&failed, Err(Failure::Differs(path)) if *path == new.join(ONE)), "byte {at}: {failed:?}");
        assert!(!new.join(ONE).exists(), "a wrong copy is not left to be taken for the recording");
        assert_eq!(tree(&old), before);
    }
    // Shorter or longer than it was written.
    for len in [3 * MIB, 3 * MIB + 18] {
        let failed = run(&planned(&old, &new), &mut |step| {
            if step == Step::Comparing {
                fs::write(new.join(ONE), sound(len)).unwrap();
            }
            true
        });
        assert!(matches!(&failed, Err(Failure::Differs(path)) if *path == new.join(ONE)), "{len} bytes: {failed:?}");
        assert!(!new.join(ONE).exists());
    }
    // Gone before it was compared.
    let failed = run(&planned(&old, &new), &mut |step| {
        if step == Step::Comparing {
            fs::remove_file(new.join(ONE)).unwrap();
        }
        true
    });
    assert!(matches!(&failed, Err(Failure::Write { path, .. }) if *path == new.join(ONE)), "{failed:?}");

    // The next try makes it whole.
    run(&planned(&old, &new), &mut go).unwrap();
    assert_eq!((tree(&new), tree(&old)), (before.clone(), before));
}

#[test]
fn a_file_that_was_at_the_new_place_and_differs_fails_the_move_and_stays() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    // As long as ours, and not ours: one byte is another.
    let mut theirs = sound(3 * MIB + 17);
    theirs[2 * MIB + 5] ^= 1;
    put(&new, ONE, &theirs);
    let plan = planned(&old, &new);
    assert_eq!(paths(&plan.there), [ONE]);
    let failed = run(&plan, &mut go);
    assert!(matches!(&failed, Err(Failure::Differs(path)) if *path == new.join(ONE)), "{failed:?}");
    assert_eq!(fs::read(new.join(ONE)).unwrap(), theirs, "it was there before: not ours to remove");
    assert_eq!(tree(&old), before);
}

#[test]
fn what_the_database_writes_again_replaces_its_older_state_and_other_files_stay() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    // The new place was the library once: its descriptions are from then, one as long as now.
    put(&new, "meetings/m1/meeting.json", br#"{"title":"Uno"}"#);
    put(&new, "meetings/m2/meeting.json", br#"{"title":"An older and longer name"}"#);
    put(&old, "meetings/m1/transcript.json", b"[1]");
    put(&new, "meetings/m1/transcript.json", b"[]");
    put(&old, "meetings/m1/summary.json", b"{}");
    put(&new, "meetings/m1/summary.json", b"{ }");
    // A meeting that is only there, and a file of ours that the old place does not have.
    put(&new, "meetings/m9/system.m4a", b"from before");
    put(&new, "meetings/m1/notes.txt", b"mine");
    let before_with_json = tree(&old);
    assert_ne!(before_with_json, before);

    let plan = planned(&old, &new);
    assert!(plan.there.is_empty());
    assert_eq!(plan.copy.len(), 8);
    run(&plan, &mut go).unwrap();
    let mut expected = before_with_json.clone();
    expected.insert("meetings/m9".into(), None);
    expected.insert("meetings/m9/system.m4a".into(), Some(b"from before".to_vec()));
    expected.insert("meetings/m1/notes.txt".into(), Some(b"mine".to_vec()));
    assert_eq!(tree(&new), expected);
    assert_eq!(tree(&old), before_with_json);
}

#[test]
fn an_old_place_that_changed_since_it_was_looked_at_fails_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let original = fs::read(old.join(ONE)).unwrap();
    let other = "meetings/m2/system.m4a";

    // Longer, shorter, empty.
    for len in [3 * MIB + 18, 3 * MIB + 16, 0] {
        fs::write(old.join(ONE), &original).unwrap();
        let plan = planned(&old, &new);
        fs::write(old.join(ONE), sound(len)).unwrap();
        let mut read = 0;
        let failed = run(&plan, &mut |step| {
            if let Step::Copied(n) = step {
                read += n;
            }
            true
        });
        assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join(ONE)), "{len} bytes: {failed:?}");
        assert!(names(&new).iter().all(|n| !n.contains("system.m4a")), "no piece of it is left: {:?}", names(&new));
        // It is seen before it is read: only what comes before it was copied.
        let before: u64 = plan.copy.iter().take_while(|e| e.path != Path::new(ONE)).map(|e| e.bytes).sum();
        assert_eq!(read, before, "{len} bytes");
    }
    // Gone.
    fs::write(old.join(ONE), &original).unwrap();
    let plan = planned(&old, &new);
    fs::remove_file(old.join(ONE)).unwrap();
    let failed = run(&plan, &mut go);
    assert!(matches!(&failed, Err(Failure::Read { path, .. }) if *path == old.join(ONE)), "{failed:?}");

    // Longer while it is copied: what was written is not what the plan names. It gets no name,
    // and the move does not go on to compare.
    fs::write(old.join(ONE), &original).unwrap();
    let (mut grown, mut compared) = (false, false);
    let failed = run(&planned(&old, &new), &mut |step| {
        if step == Step::Copied(MIB as u64) && !grown {
            grown = true;
            fs::OpenOptions::new().append(true).open(old.join(ONE)).unwrap().write_all(b"more").unwrap();
        }
        compared |= step == Step::Comparing;
        true
    });
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join(ONE)), "{failed:?}");
    assert!(grown && !compared);
    assert!(names(&new).iter().all(|n| !n.contains("m1/system.m4a")), "no piece of it is left: {:?}", names(&new));

    // Longer after it was copied, before it was compared: the copy is of what is no more, and
    // does not stay to stand in the way of the next try.
    fs::write(old.join(ONE), &original).unwrap();
    let failed = run(&planned(&old, &new), &mut |step| {
        if step == Step::Comparing {
            fs::write(old.join(other), sound(70_001)).unwrap();
        }
        true
    });
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join(other)), "{failed:?}");
    assert!(!new.join(other).exists());
    assert!(run(&planned(&old, &new), &mut go).is_ok());
    assert_eq!(fs::read(new.join(other)).unwrap(), sound(70_001));

    // As long as before and different, after it was copied: the copy differs, and is removed.
    fs::remove_dir_all(&new).unwrap();
    fs::write(old.join(other), sound(70_000)).unwrap();
    let failed = run(&planned(&old, &new), &mut |step| {
        if step == Step::Comparing {
            let mut bytes = sound(70_000);
            bytes[69_999] ^= 1;
            fs::write(old.join(other), bytes).unwrap();
        }
        true
    });
    assert!(matches!(&failed, Err(Failure::Differs(path)) if *path == new.join(other)), "{failed:?}");
    assert!(!new.join(other).exists());
}

#[test]
fn what_is_made_or_removed_at_the_old_place_while_the_move_runs_fails_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let at_comparing = |make: &dyn Fn()| {
        run(&planned(&old, &new), &mut |step| {
            if step == Step::Comparing {
                make();
            }
            true
        })
    };

    // A track that was still being encoded when the move began: it is not at the new place.
    let encoded = "meetings/m3/system.m4a";
    let failed = at_comparing(&|| put(&old, encoded, &sound(900)));
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join(encoded)), "{failed:?}");
    assert!(!new.join(encoded).exists());
    assert_eq!(fs::read(new.join(ONE)).unwrap(), fs::read(old.join(ONE)).unwrap(), "what was copied stays for the next try");
    // The next try takes it along.
    run(&planned(&old, &new), &mut go).unwrap();
    assert_eq!(tree(&new), tree(&old));

    // A meeting that was begun meanwhile, even one without a file yet.
    let failed = at_comparing(&|| fs::create_dir_all(old.join("meetings/m4")).unwrap());
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join("meetings/m4")), "{failed:?}");
    fs::remove_dir(old.join("meetings/m4")).unwrap();

    // Something that is not copied appears: the plan no longer says what is left out.
    let link = old.join("meetings/m1/a link");
    let failed = at_comparing(&|| std::os::unix::fs::symlink(old.join(ONE), &link).unwrap());
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join("meetings")), "{failed:?}");
    fs::remove_file(&link).unwrap();

    // A file that went away after it was found the same.
    let mut steps = 0;
    run(&planned(&old, &new), &mut |_| {
        steps += 1;
        true
    })
    .unwrap();
    let first = "meetings/m1/meeting.json";
    let kept = fs::read(old.join(first)).unwrap();
    let mut seen = 0;
    let failed = run(&planned(&old, &new), &mut |_| {
        seen += 1;
        if seen == steps {
            fs::remove_file(old.join(first)).unwrap();
        }
        true
    });
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join(first)), "{failed:?}");
    assert_eq!(fs::read(new.join(first)).unwrap(), kept, "nothing is removed at the new place for it");

    // All of the old place went away at the end: its disk was taken out.
    put(&old, first, &kept);
    let away = dir.path().join("away");
    let mut seen = 0;
    let failed = run(&planned(&old, &new), &mut |_| {
        seen += 1;
        if seen == steps {
            fs::rename(&old, &away).unwrap();
        }
        true
    });
    fs::rename(&away, &old).unwrap();
    assert!(matches!(&failed, Err(Failure::Changed(path)) if *path == old.join(first)), "{failed:?}");
    run(&planned(&old, &new), &mut go).unwrap();
    assert_eq!(tree(&new), tree(&old));
}

#[test]
fn an_old_file_that_cannot_be_read_fails_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let plan = planned(&old, &new);
    fs::set_permissions(old.join(ONE), fs::Permissions::from_mode(0o000)).unwrap();
    let failed = run(&plan, &mut go);
    fs::set_permissions(old.join(ONE), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(&failed, Err(Failure::Read { path, .. }) if *path == old.join(ONE)), "{failed:?}");
    assert!(names(&new).iter().all(|n| !n.contains("system.m4a")));
}

/// Without a last look nobody knows what is there, so the move does not count: also when the plan
/// names nothing, which is all a missing folder could be taken for.
#[test]
fn an_old_place_that_cannot_be_looked_at_in_the_end_fails_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().canonicalize().unwrap().join("old");
    fs::create_dir_all(&old).unwrap();
    let plan = planned(&old, &dir.path().join("new"));
    fs::set_permissions(&old, fs::Permissions::from_mode(0o000)).unwrap();
    let failed = run(&plan, &mut go);
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(&failed, Err(Failure::Read { path, .. }) if *path == old.join("meetings")), "{failed:?}");
}

#[test]
fn something_that_appears_at_the_new_place_under_the_name_of_a_recording_is_not_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let plan = planned(&old, &new);
    // While the long recording is copied, somebody puts a file of that name there.
    let mut seen = 0;
    let failed = run(&plan, &mut |_| {
        seen += 1;
        if seen == 3 {
            put(&new, ONE, b"somebody's");
        }
        true
    });
    assert!(matches!(&failed, Err(Failure::Conflict(path)) if *path == new.join(ONE)), "{failed:?}");
    assert_eq!(fs::read(new.join(ONE)).unwrap(), b"somebody's");
    assert!(names(&new).iter().all(|n| !n.contains("tmee-copy")));
}

#[test]
fn what_is_neither_a_file_nor_a_folder_is_left_out_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    std::os::unix::fs::symlink(old.join(ONE), old.join("meetings/m1/a link")).unwrap();
    std::os::unix::fs::symlink(old.join("meetings/m2"), old.join("meetings/also m2")).unwrap();
    let plan = planned(&old, &new);
    assert_eq!((plan.left_out, plan.meetings, plan.copy.len()), (2, 3, 6));
    run(&plan, &mut go).unwrap();
    assert_eq!(tree(&new), before);
}

#[test]
fn what_the_finder_writes_into_a_folder_is_neither_copied_nor_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = recordings(dir.path());
    let before = tree(&old);
    // The folders were looked at in the Finder before, and one is opened while the move runs.
    put(&old, "meetings/.DS_Store", b"how the window looks");
    put(&old, "meetings/m1/.DS_Store", b"how the window looks");
    let plan = planned(&old, &new);
    assert_eq!((plan.left_out, plan.copy.len()), (0, 6));
    run(&plan, &mut |step| {
        if step == Step::Comparing {
            put(&old, "meetings/m1/.DS_Store", b"how it looks now");
            put(&old, "meetings/m2/.DS_Store", b"how the window looks");
        }
        true
    })
    .unwrap();
    assert_eq!(tree(&new), before, "the recordings, and nothing of the Finder");
    // One at the new place is in nobody's way either.
    put(&new, "meetings/m1/.DS_Store", b"another window");
    let again = planned(&old, &new);
    run(&again, &mut go).unwrap();
    assert_eq!(fs::read(new.join("meetings/m1/.DS_Store")).unwrap(), b"another window");
}

#[test]
fn a_library_without_recordings_moves_by_having_its_folder_at_the_new_place() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    fs::create_dir_all(&old).unwrap();
    let new = dir.path().canonicalize().unwrap().join("deep/down/new");
    let plan = planned(&old, &new);
    assert_eq!((plan.folders.as_slice(), plan.copy.len(), plan.meetings, plan.bytes()), ([PathBuf::from("meetings")].as_slice(), 0, 0, 0));
    let mut steps = Vec::new();
    run(&plan, &mut |step| {
        steps.push(step);
        true
    })
    .unwrap();
    assert_eq!(steps, [Step::Comparing]);
    assert_eq!(names(&new), ["meetings"]);
    // And with the folder for the meetings there and empty.
    fs::create_dir_all(old.join("meetings")).unwrap();
    assert_eq!(planned(&old, &dir.path().join("other")).meetings, 0);
}
