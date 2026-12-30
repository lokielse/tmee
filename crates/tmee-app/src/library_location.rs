//! Where the recordings are (design §6.8): the folder the settings name, what happens when it is
//! not there at launch, and moving the recordings to another folder.
//!
//! A move copies, compares the copies with the originals, and only then makes the new folder the
//! one Tmee uses. The old folder is left as it is, for the user to remove. While the copy runs
//! nothing else may write to a meeting: no recording starts, and the main window is closed.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Context, Entity, Task};
use tmee_store::Library;
use tmee_store::relocate::{self, Failure, MEETINGS, Plan, Refusal, Step};

use crate::app_state::{AppState, RecorderStatus};
use crate::l10n::tr;
use crate::library_window;
use crate::settings::Settings;

// ---- at launch ----

/// Where the recordings are looked for when Tmee opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    Here(PathBuf),
    /// The folder that was chosen is not there, or is not one with recordings: its disk is not
    /// connected, or it was removed.
    Missing(PathBuf),
}

/// `saved`: the folder the settings name. The folder a new user has is made when it is not
/// there. One that was chosen is never made again: an empty library in its place would hide that
/// the recordings are somewhere else, and new ones would go to the wrong disk.
pub fn locate(saved: Option<&Path>, default: &Path) -> Located {
    match saved {
        Some(chosen) if !same(chosen, default) => {
            if chosen.join(MEETINGS).is_dir() {
                Located::Here(chosen.to_owned())
            } else {
                Located::Missing(chosen.to_owned())
            }
        }
        _ => Located::Here(default.to_owned()),
    }
}

/// Two ways to write one folder.
fn same(a: &Path, b: &Path) -> bool {
    a == b || relocate::real(a) == relocate::real(b)
}

/// Goes on without the recordings in `missing`, the folder the settings name and that is not
/// there: from the next look at the settings on, the recordings are in the folder a new user
/// has, and `missing` is remembered as where the earlier ones are. Nothing is made or removed.
pub fn go_on_without(settings_path: &Path, missing: &Path) -> io::Result<()> {
    let was = Settings::read(settings_path).map_err(|why| io::Error::other(why.reason))?;
    // What was left after a move was a second copy of what is in `missing`. With that away it
    // may be the only one in reach, and it must not be called one to remove.
    Settings { media_root: None, media_left_at: None, media_away_at: Some(missing.to_owned()), ..was }.save(settings_path)
}

/// Whether a meeting that was interrupted is out of reach at this launch: its folder is not in
/// `root`, where the recordings are now, and `away`, where the earlier ones are, has it or
/// cannot be found. Such a meeting is left as it is. Finishing it now would write down a
/// recording of no length, while its files wait on a disk that is not connected.
///
/// `unknown`: the settings that said where the recordings are were lost, so files that are not in
/// `root` may be anywhere.
pub fn out_of_reach(root: &Path, away: Option<&Path>, unknown: bool, meeting: &str) -> bool {
    if root.join(MEETINGS).join(meeting).is_dir() {
        return false;
    }
    let Some(away) = away else { return unknown };
    unknown || (away.join(MEETINGS).join(meeting).is_dir() || !away.is_dir())
}

/// Whether a meeting of `lib` has no folder where the recordings are now. When the list cannot be
/// read that is not known, and `true`.
pub fn any_elsewhere(lib: &Library) -> bool {
    lib.list_meetings(None).map_or(true, |all| all.iter().any(|m| !lib.meeting_dir(&m.id).is_dir()))
}

/// Why the recording of `meeting` cannot be played, for the user, when that is because its folder
/// is not in `root`, where the recordings are now. `away` and `unknown` are as for `out_of_reach`.
pub fn recording_away(root: &Path, away: Option<&Path>, unknown: bool, meeting: &str) -> Option<String> {
    let has = |root: &Path| root.join(MEETINGS).join(meeting).is_dir();
    if has(root) {
        return None;
    }
    if !root.join(MEETINGS).is_dir() {
        return Some(trf!("The folder with the recordings, {folder}, can't be found. Connect its disk and try again.", folder = home_relative(root)));
    }
    if let Some(away) = away.filter(|away| !same(away, root)) {
        let folder = home_relative(away);
        if has(away) {
            return Some(trf!("This recording is in {folder}. Choose that folder again in Settings to play it.", folder = folder));
        }
        if left(away) == Left::Away {
            return Some(trf!("Earlier recordings are in {folder}, which can't be found now. Connect its disk and choose that folder again in Settings.", folder = folder));
        }
    }
    if unknown {
        return Some(tr("This recording is not in the folder Tmee uses now. If it is in another one, choose that folder in Settings.").into());
    }
    Some(trf!("The folder of this recording is missing: {folder}", folder = home_relative(&root.join(MEETINGS).join(meeting))))
}

// ---- choosing ----

/// What the folder is called that Tmee makes in a folder the user picked.
pub const FOLDER: &str = "Tmee";

/// The folder for the recordings in `chosen`, which the user picked: `chosen` itself when it has
/// recordings of Tmee already (it was picked to come back to them), else a folder of Tmee's own
/// in it, so that a disk or a Documents folder does not get loose folders.
pub fn root_in(chosen: &Path) -> PathBuf {
    if chosen.join(MEETINGS).is_dir() { chosen.to_owned() } else { chosen.join(FOLDER) }
}

/// What the settings write for `root`: nothing for the folder a new user has.
pub fn to_save(root: &Path, default: &Path) -> Option<PathBuf> {
    (!same(root, default)).then(|| root.to_owned())
}

// ---- when not ----

/// What Tmee is doing that writes to the folders of meetings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Activity {
    pub recording: bool,
    /// A stopped recording is still being encoded, or its transcript saved.
    pub finishing: bool,
    /// Interrupted recordings are still being put right since the launch.
    pub recovering: bool,
    /// A transcript, the speakers or a summary of a meeting is being written.
    pub working: bool,
}

pub const RECORDING: &str = t!("Stop the recording first: it is being written to the folder the recordings are in now.");
pub const FINISHING: &str = t!("Tmee is still saving the last recording. Try again when that is done.");
pub const RECOVERING: &str = t!("Tmee is still putting right a recording that was interrupted. Try again when that is done.");
pub const WORKING: &str = t!("Tmee is still working on a meeting: its transcript, its speakers or its summary. Try again when that is done.");

/// Why the recordings cannot be moved now.
pub fn busy(now: Activity) -> Option<&'static str> {
    if now.recording {
        Some(RECORDING)
    } else if now.finishing {
        Some(FINISHING)
    } else if now.recovering {
        Some(RECOVERING)
    } else if now.working {
        Some(WORKING)
    } else {
        None
    }
}

// ---- words ----

/// `~/…` for what is in the user's folder.
pub fn home_relative(path: &Path) -> String {
    home_relative_to(path, std::env::var_os("HOME").map(PathBuf::from).as_deref())
}

fn home_relative_to(path: &Path, home: Option<&Path>) -> String {
    // The folders of a move are told with their links resolved; the user's folder may be one.
    let inside = home.and_then(|home| path.strip_prefix(home).or_else(|_| path.strip_prefix(relocate::real(home))).ok());
    match inside {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// "512 KB", "340 MB", "41.2 GB": as Finder counts, in thousands.
pub fn size(bytes: u64) -> String {
    const KB: u64 = 1000;
    const MB: u64 = KB * 1000;
    const GB: u64 = MB * 1000;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{} MB", bytes / MB)
    } else {
        // Never "0 KB" for a file that has something in it.
        format!("{} KB", bytes.div_ceil(KB))
    }
}

pub const SAFE: &str = t!("The recordings are where they were.");

/// Why a move was not started, for the user.
pub fn refused(why: &Refusal) -> String {
    match why {
        Refusal::SamePlace => tr("The recordings are in that folder already, or it is inside their folder. Choose another one.").into(),
        Refusal::Unreadable { path, error } => trf!("Tmee couldn't read {path}: {reason}", path = path.display(), reason = error),
        Refusal::Unusable { path, error } => trf!("Tmee can't use {path}: {reason}", path = path.display(), reason = error),
        Refusal::Conflict(path) => conflict(path),
        Refusal::NoSpace { needed, free } => trf!("Not enough room there: the recordings need {needed}, and {free} is free.", needed = size(*needed), free = size(*free)),
    }
}

fn conflict(path: &Path) -> String {
    trf!("{path} is there already and is not from this library. Tmee writes over nothing: choose another folder.", path = path.display())
}

/// Why a move did not finish, for the user. Each says that nothing was lost.
pub fn failed(why: &Failure) -> String {
    let what = match why {
        Failure::Stopped => return tr("Stopped. The recordings are where they were; what was copied stays in the new folder and is not used.").into(),
        Failure::Changed(path) => trf!("{path} changed while it was copied.", path = path.display()),
        Failure::Read { path, error } => trf!("Tmee couldn't read {path}: {reason}", path = path.display(), reason = error),
        Failure::Write { path, error } => trf!("Tmee couldn't write {path}: {reason}", path = path.display(), reason = error),
        Failure::Conflict(path) => conflict(path),
        Failure::Differs(path) => trf!("The copy {path} is not the same as the original, so Tmee does not use the new folder. Its disk may be faulty.", path = path.display()),
    };
    format!("{what} {}", tr(SAFE))
}

// ---- the move ----

/// How far a move is. Read by the window that shows it while the copy runs on another thread.
#[derive(Debug, Default)]
pub struct Progress {
    /// What is to be copied, and what is to be compared: the copies and what was there already.
    totals: (u64, u64),
    copied: AtomicU64,
    compared: AtomicU64,
    comparing: AtomicBool,
    stop: AtomicBool,
}

impl Progress {
    /// Whether the copies are being compared by now, and how many bytes of how many are done.
    pub fn now(&self) -> (bool, u64, u64) {
        if self.comparing.load(Ordering::Acquire) {
            (true, self.compared.load(Ordering::Acquire), self.totals.1)
        } else {
            (false, self.copied.load(Ordering::Acquire), self.totals.0)
        }
    }

    /// What `relocate::run` is given to tell how it goes; the answer is whether to go on.
    fn step(&self, step: Step) -> bool {
        match step {
            Step::Copied(n) => _ = self.copied.fetch_add(n, Ordering::AcqRel),
            Step::Comparing => self.comparing.store(true, Ordering::Release),
            Step::Compared(n) => _ = self.compared.fetch_add(n, Ordering::AcqRel),
        }
        !self.stop.load(Ordering::Acquire)
    }
}

/// Where a move is.
#[derive(Debug, Clone)]
pub enum Stage {
    Idle,
    /// Finding out what a move to this folder would copy.
    Looking(PathBuf),
    /// Waiting for the user's word.
    Ready(Plan),
    Moving { to: PathBuf, progress: Arc<Progress> },
    /// Done: the recordings are in `to` and still in `from`.
    Moved { from: PathBuf, to: PathBuf },
    /// Not done, and why. The recordings are where they were.
    Stopped(String),
}

/// How often the window that shows a move is told to look again.
const LOOK_AGAIN: Duration = Duration::from_millis(200);

/// Moves the recordings. One for the app, so that a move goes on when the window that started
/// it is closed.
pub struct Mover {
    state: Entity<AppState>,
    /// The folder a new user has.
    default: PathBuf,
    stage: Stage,
    work: Option<Task<()>>,
}

impl Mover {
    pub fn new(state: Entity<AppState>, default: PathBuf) -> Mover {
        Mover { state, default, stage: Stage::Idle, work: None }
    }

    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// The folder a new user has.
    pub fn default_root(&self) -> &Path {
        &self.default
    }

    /// The copy runs: nothing else may write to a meeting.
    pub fn is_moving(&self) -> bool {
        matches!(self.stage, Stage::Moving { .. })
    }

    fn busy(&self, cx: &App) -> Option<&'static str> {
        let state = self.state.read(cx);
        busy(Activity {
            recording: state.status() != RecorderStatus::Idle,
            finishing: state.is_finishing(),
            recovering: state.is_recovering(),
            working: library_window::working(cx),
        })
    }

    /// The user picked `chosen` for the recordings: finds out what a move there would do.
    pub fn choose(&mut self, chosen: &Path, cx: &mut Context<Self>) {
        self.look(root_in(chosen), cx);
    }

    /// Back to the folder a new user has.
    pub fn choose_default(&mut self, cx: &mut Context<Self>) {
        self.look(self.default.clone(), cx);
    }

    fn look(&mut self, to: PathBuf, cx: &mut Context<Self>) {
        if self.is_moving() {
            return;
        }
        if let Some(why) = self.busy(cx) {
            return self.set(Stage::Stopped(tr(why).into()), cx);
        }
        let from = self.state.read(cx).library().media_root();
        let planned = cx.background_spawn({
            let to = to.clone();
            async move { relocate::plan(&from, &to) }
        });
        self.stage = Stage::Looking(to);
        self.work = Some(cx.spawn(async move |this, cx| {
            let planned = planned.await;
            let _ = this.update(cx, |m, cx| {
                m.set(match planned {
                    Ok(plan) => Stage::Ready(plan),
                    Err(why) => Stage::Stopped(refused(&why)),
                }, cx)
            });
        }));
        cx.notify();
    }

    /// The user's word: copies, compares, and switches when all of it is the same.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        let Stage::Ready(plan) = &self.stage else { return };
        // What was true when the folder was looked at may not be any more.
        if let Some(why) = self.busy(cx) {
            return self.set(Stage::Stopped(tr(why).into()), cx);
        }
        let (from, to) = (plan.from.clone(), plan.to.clone());
        let progress = Arc::new(Progress { totals: (plan.bytes(), plan.compared()), ..Default::default() });
        self.shut(true, cx);
        let moved = cx.background_spawn({
            let (from, to, progress) = (from.clone(), to.clone(), progress.clone());
            async move {
                // Looked at again: the user may have taken a while to answer.
                let plan = relocate::plan(&from, &to).map_err(|why| refused(&why))?;
                relocate::run(&plan, &mut |step| progress.step(step)).map_err(|why| failed(&why))?;
                Ok::<_, String>(plan.meetings > 0)
            }
        });
        self.stage = Stage::Moving { to: to.clone(), progress };
        self.work = Some(cx.spawn(async move |this, cx| {
            let ticks = cx.spawn({
                let this = this.clone();
                async move |cx| {
                    loop {
                        cx.background_executor().timer(LOOK_AGAIN).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }
            });
            let moved = moved.await;
            drop(ticks);
            let _ = this.update(cx, |m, cx| {
                let stage = match moved {
                    Ok(left_some) => {
                        let saved = to_save(&to, &m.default);
                        let left = left_some.then(|| from.clone());
                        match m.state.update(cx, |s, cx| {
                            cx.notify();
                            s.moved_recordings(&to, saved, left)
                        }) {
                            Ok(()) => Stage::Moved { from, to },
                            Err(e) => Stage::Stopped(format!("{} {}", trf!("Tmee couldn't save where the recordings are now: {reason}", reason = e), tr(SAFE))),
                        }
                    }
                    Err(why) => Stage::Stopped(why),
                };
                m.shut(false, cx);
                m.set(stage, cx);
            });
        }));
        cx.notify();
    }

    /// Closes the app to everything that writes to a meeting, or opens it again.
    fn shut(&self, shut: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.set_moving(shut);
            cx.notify();
        });
        library_window::set_moving(shut, cx);
    }

    /// Gives up: a copy that runs stops at its next piece, and what it copied stays unused.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        match &self.stage {
            Stage::Moving { progress, .. } => progress.stop.store(true, Ordering::Release),
            Stage::Looking(_) | Stage::Ready(_) => {
                self.work = None;
                self.set(Stage::Idle, cx);
            }
            _ => {}
        }
    }

    /// The user read how it ended.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if matches!(self.stage, Stage::Moved { .. } | Stage::Stopped(_)) {
            self.set(Stage::Idle, cx);
        }
    }

    fn set(&mut self, stage: Stage, cx: &mut Context<Self>) {
        self.stage = stage;
        cx.notify();
    }
}

/// What a folder the recordings were in before has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// Recordings are there.
    There,
    /// The folder cannot be found: its disk is not connected.
    Away,
    /// Nothing to tell about: the folder has no recordings.
    Nothing,
}

/// What `left`, a folder the settings remember, has now.
pub fn left(left: &Path) -> Left {
    match std::fs::read_dir(left.join(MEETINGS)) {
        Ok(mut meetings) => {
            if meetings.next().is_some() {
                Left::There
            } else {
                Left::Nothing
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && left.is_dir() => Left::Nothing,
        Err(_) => Left::Away,
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use tmee_capture::source::{AudioSource, FakeAudioSource, VideoSource};
    use tmee_core::session::SessionDeps;
    use tmee_model::TrackKind;
    use tmee_store::Library;

    use super::Mover;
    use crate::app_state::{AppDeps, AppState, MicDevice, RecorderStatus, SourceFactory};
    use crate::library_window::test_support::{Engines, library};
    use crate::settings::CaptureTargetRef;

    struct Fakes;

    impl SourceFactory for Fakes {
        fn system_audio(&self) -> Box<dyn AudioSource> {
            Box::new(FakeAudioSource::new(TrackKind::System, 48_000, 2, 480, Duration::from_millis(10)))
        }
        fn mic(&self, _: Option<&str>, _: bool) -> Box<dyn AudioSource> {
            Box::new(FakeAudioSource::new(TrackKind::Mic, 48_000, 1, 480, Duration::from_millis(10)))
        }
        fn video(&self, _: &CaptureTargetRef) -> Result<Box<dyn VideoSource>, String> {
            Err("no video".into())
        }
        fn input_devices(&self) -> Vec<MicDevice> {
            Vec::new()
        }
        fn apps_using_mic(&self) -> Vec<String> {
            Vec::new()
        }
    }

    /// An app that records with fake sources into a temporary folder, and what moves its
    /// recordings. The folder a new user has is `Library` in `dir`, and the library is in it.
    pub struct Moves {
        pub dir: tempfile::TempDir,
        pub lib: Library,
        pub state: Entity<AppState>,
        pub mover: Entity<Mover>,
        pub settings_path: PathBuf,
    }

    impl Moves {
        /// The temporary folder, as the system writes it.
        pub fn dir(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        /// Until nothing records and nothing is being saved any more.
        pub fn settle(&self, cx: &mut TestAppContext) {
            for _ in 0..500 {
                let settled = self.state.update(cx, |s, _| {
                    s.poll();
                    s.status() == RecorderStatus::Idle && !s.is_finishing()
                });
                if settled {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the recording was not saved in time");
        }
    }

    pub fn moves(cx: &mut TestAppContext) -> Moves {
        let (dir, lib) = library();
        moves_in(dir, lib, cx)
    }

    pub fn moves_in(dir: tempfile::TempDir, lib: Library, cx: &mut TestAppContext) -> Moves {
        let (state, mover) = mover_at(dir.path(), lib.clone(), cx);
        let settings_path = dir.path().join("settings.json");
        Moves { dir, lib, state, mover, settings_path }
    }

    /// An app for `lib` with its settings in `dir`, and what moves its recordings.
    pub fn mover_at(dir: &Path, lib: Library, cx: &mut TestAppContext) -> (Entity<AppState>, Entity<Mover>) {
        let deps = AppDeps {
            library: lib,
            settings_path: dir.join("settings.json"),
            sources: Box::new(Fakes),
            session_deps: Box::new(|| SessionDeps { encoder: None, disk_free: Box::new(|_: &Path| u64::MAX), ..SessionDeps::default() }),
            live: Arc::new(Engines::default()),
            ai: crate::ai::test_support::ai(&Arc::default()),
        };
        let state = cx.new(|_| AppState::new(deps));
        let mover = cx.new(|_| Mover::new(state.clone(), dir.join("Library")));
        (state, mover)
    }

    /// Everything below `root`: a folder as `None`, a file with what is in it.
    pub fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(root: &Path, at: &Path, into: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let below = path.strip_prefix(root).unwrap().to_owned();
                if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                    into.insert(below, None);
                    walk(root, &path, into);
                } else {
                    into.insert(below, Some(std::fs::read(&path).unwrap()));
                }
            }
        }
        let mut all = BTreeMap::new();
        if root.exists() {
            walk(root, root, &mut all);
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;

    use gpui_kit::TestAppContext;
    use tmee_model::MeetingStatus;
    use tmee_store::relocate::{Failure, Refusal, Step};

    use super::test_support::{Moves, moves, tree};
    use super::*;
    use crate::app_state::Error;
    use crate::library_window::test_support::meeting;
    use crate::settings::Settings;

    #[test]
    fn a_recording_that_is_away_says_which_folder_or_disk_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (root, away) = (dir.path().join("Library"), dir.path().join("disk"));
        let why = |unknown| super::recording_away(&root, Some(&away), unknown, "m");
        assert!(why(false).unwrap().contains(&format!("{}, can't be found. Connect its disk", root.display())), "the folder in use");
        std::fs::create_dir_all(root.join("meetings")).unwrap();
        assert!(why(false).unwrap().contains(&format!("{}, which can't be found now", away.display())));
        std::fs::create_dir_all(away.join("meetings/m")).unwrap();
        assert!(why(true).unwrap().starts_with(&format!("This recording is in {}.", away.display())), "its disk is back");
        std::fs::remove_dir(away.join("meetings/m")).unwrap();
        assert!(why(true).unwrap().contains("If it is in another one"));
        assert!(why(false).unwrap().ends_with("meetings/m"), "removed by hand");
        std::fs::create_dir_all(root.join("meetings/m")).unwrap();
        assert_eq!(why(true), None, "something else is wrong with it");
    }

    #[test]
    fn a_chosen_folder_that_is_not_there_is_missing_and_never_made() {
        let dir = tempfile::tempdir().unwrap();
        let (default, chosen) = (dir.path().join("Library"), dir.path().join("disk/Tmee"));
        // A new user: the folder is made by who opens the library.
        assert_eq!(locate(None, &default), Located::Here(default.clone()));
        assert_eq!(locate(Some(&default), &default), Located::Here(default.clone()));
        std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
        assert_eq!(locate(Some(&dir.path().join("link/Library")), &default), Located::Here(default.clone()), "written another way");
        fs::remove_file(dir.path().join("link")).unwrap();

        // The disk is not connected.
        assert_eq!(locate(Some(&chosen), &default), Located::Missing(chosen.clone()));
        // It is, without the folder for the meetings: another disk of that name, or it was emptied.
        fs::create_dir_all(&chosen).unwrap();
        assert_eq!(locate(Some(&chosen), &default), Located::Missing(chosen.clone()));
        fs::write(chosen.join(MEETINGS), b"a file").unwrap();
        assert_eq!(locate(Some(&chosen), &default), Located::Missing(chosen.clone()));
        assert_eq!(tree(dir.path()).len(), 3, "looking makes nothing: {:?}", tree(dir.path()));

        fs::remove_file(chosen.join(MEETINGS)).unwrap();
        fs::create_dir(chosen.join(MEETINGS)).unwrap();
        assert_eq!(locate(Some(&chosen), &default), Located::Here(chosen.clone()));
        assert!(!default.exists());
    }

    #[test]
    fn a_folder_that_was_picked_gets_a_folder_of_tmees_own_unless_it_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let picked = dir.path().join("Documents");
        assert_eq!(root_in(&picked), picked.join("Tmee"));
        fs::create_dir_all(picked.join("Tmee")).unwrap();
        assert_eq!(root_in(&picked), picked.join("Tmee"));
        // Picked to come back to its recordings.
        fs::create_dir_all(picked.join("Tmee/meetings")).unwrap();
        assert_eq!(root_in(&picked.join("Tmee")), picked.join("Tmee"));
        assert_eq!(root_in(&picked), picked.join("Tmee"));

        let default = dir.path().join("Library");
        assert_eq!(to_save(&default, &default), None);
        assert_eq!(to_save(&dir.path().join("Documents/../Library"), &default), None, "written another way");
        assert_eq!(to_save(&picked, &default), Some(picked.clone()));
    }

    #[test]
    fn going_on_without_a_folder_remembers_it_and_makes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (path, missing) = (dir.path().join("settings.json"), dir.path().join("disk/Tmee"));
        let was = Settings { media_root: Some(missing.clone()), media_left_at: Some(dir.path().join("Library")), reminder_enabled: false, ..Settings::default() };
        was.save(&path).unwrap();

        go_on_without(&path, &missing).unwrap();
        let now = Settings::load(&path);
        assert_eq!(now, Settings { media_root: None, media_left_at: None, media_away_at: Some(missing.clone()), ..was.clone() });
        assert_eq!(tree(dir.path()).len(), 1, "only the settings are written: {:?}", tree(dir.path()));

        // Not written: nothing changed, and the caller hears of it.
        was.save(&path).unwrap();
        fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(go_on_without(&path, &missing).is_err());
        assert_eq!(Settings::load(&path), was);
    }

    #[test]
    fn an_interrupted_meeting_is_out_of_reach_while_its_files_are_or_may_be_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let (root, away) = (dir.path().join("Library"), dir.path().join("disk/Tmee"));
        fs::create_dir_all(root.join("meetings/here")).unwrap();
        assert!(!out_of_reach(&root, None, false, "here"));
        assert!(!out_of_reach(&root, None, false, "gone"), "nothing is elsewhere: it is recovered as it is");
        // The settings that named the folder were lost: it may be anywhere.
        assert!(out_of_reach(&root, None, true, "gone") && !out_of_reach(&root, None, true, "here"));

        // The disk is not connected: what is not here may be there.
        assert!(!out_of_reach(&root, Some(&away), false, "here"));
        assert!(out_of_reach(&root, Some(&away), false, "gone"));
        // It is connected, and Tmee still uses the other folder.
        fs::create_dir_all(away.join("meetings/gone")).unwrap();
        assert!(out_of_reach(&root, Some(&away), false, "gone"));
        assert!(!out_of_reach(&root, Some(&away), false, "nowhere"));
        assert!(!out_of_reach(&root, Some(&away), false, "here"));
        // A file of that name is not the folder of a meeting.
        fs::write(away.join("meetings/a file"), b"").unwrap();
        assert!(!out_of_reach(&root, Some(&away), false, "a file"));
        fs::write(root.join("meetings/gone"), b"a file").unwrap();
        assert!(out_of_reach(&root, Some(&away), false, "gone"));
    }

    #[test]
    fn what_tmee_is_doing_says_why_the_recordings_cannot_move_now() {
        assert_eq!(busy(Activity::default()), None);
        assert_eq!(busy(Activity { recording: true, ..Default::default() }), Some(RECORDING));
        assert_eq!(busy(Activity { finishing: true, ..Default::default() }), Some(FINISHING));
        assert_eq!(busy(Activity { recovering: true, ..Default::default() }), Some(RECOVERING));
        assert_eq!(busy(Activity { working: true, ..Default::default() }), Some(WORKING));
        // What the user can end comes first.
        assert_eq!(busy(Activity { recording: true, finishing: true, recovering: true, working: true }), Some(RECORDING));
        assert_eq!(busy(Activity { recording: false, finishing: true, recovering: true, working: true }), Some(FINISHING));
        assert_eq!(busy(Activity { recording: false, finishing: false, recovering: true, working: true }), Some(RECOVERING));
        let all = [RECORDING, FINISHING, RECOVERING, WORKING];
        assert!(all.iter().enumerate().all(|(i, a)| all[i + 1..].iter().all(|b| a != b)));
    }

    #[test]
    fn sizes_are_told_as_the_finder_tells_them() {
        let told: Vec<String> = [0, 1, 999, 1000, 1001, 999_999, 1_000_000, 340_500_000, 999_999_999, 1_000_000_000, 41_250_000_000].map(size).into();
        assert_eq!(told, ["0 KB", "1 KB", "1 KB", "1 KB", "2 KB", "1000 KB", "1 MB", "340 MB", "999 MB", "1.0 GB", "41.2 GB"]);
    }

    #[test]
    fn a_path_in_the_users_folder_is_told_from_there() {
        let home = PathBuf::from(std::env::var_os("HOME").expect("the tests run with a home folder"));
        assert_eq!(home_relative(&home.join("Library/Application Support/Tmee/Library")), "~/Library/Application Support/Tmee/Library");
        assert_eq!(home_relative(Path::new("/Volumes/Disk/Tmee")), "/Volumes/Disk/Tmee");

        assert_eq!(home_relative_to(Path::new("/Users/x/Movies/Tmee"), Some(Path::new("/Users/x"))), "~/Movies/Tmee");
        assert_eq!(home_relative_to(Path::new("/Users/xy/Movies"), Some(Path::new("/Users/x"))), "/Users/xy/Movies", "another user's");
        assert_eq!(home_relative_to(Path::new("/Users/x/Movies"), None), "/Users/x/Movies");
        // A user's folder that is reached through a link, and a folder told as it really is.
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("home")).unwrap();
        let real = dir.path().canonicalize().unwrap();
        assert_eq!(home_relative_to(&real.join("Disk/Tmee"), Some(&dir.path().join("home"))), "~/Disk/Tmee");
    }

    #[test]
    fn every_refusal_says_what_is_in_the_way() {
        let (path, error) = (PathBuf::from("/Volumes/Disk/Tmee"), || io::Error::other("the reason"));
        assert!(refused(&Refusal::SamePlace).contains("in that folder already"));
        for told in [refused(&Refusal::Unreadable { path: path.clone(), error: error() }), refused(&Refusal::Unusable { path: path.clone(), error: error() })] {
            assert!(told.contains("/Volumes/Disk/Tmee") && told.contains("the reason"), "{told}");
        }
        assert_ne!(refused(&Refusal::Unreadable { path: path.clone(), error: error() }), refused(&Refusal::Unusable { path: path.clone(), error: error() }));
        let told = refused(&Refusal::Conflict(path.join("meetings/m/mic.m4a")));
        assert!(told.contains("/Volumes/Disk/Tmee/meetings/m/mic.m4a") && told.contains("writes over nothing"), "{told}");
        let told = refused(&Refusal::NoSpace { needed: 2_000_000_000, free: 1_500_000 });
        assert!(told.contains("need 2.0 GB") && told.contains("1 MB is free"), "{told}");
    }

    #[test]
    fn every_failure_says_what_happened_and_that_the_recordings_are_where_they_were() {
        let (path, error) = (PathBuf::from("/Volumes/Disk/Tmee/meetings/m/mic.m4a"), || io::Error::other("the reason"));
        let stopped = failed(&Failure::Stopped);
        assert!(stopped.starts_with("Stopped.") && stopped.contains("where they were") && stopped.contains("not used"), "{stopped}");
        let all = [
            (failed(&Failure::Changed(path.clone())), "changed while it was copied"),
            (failed(&Failure::Read { path: path.clone(), error: error() }), "couldn't read"),
            (failed(&Failure::Write { path: path.clone(), error: error() }), "couldn't write"),
            (failed(&Failure::Conflict(path.clone())), "writes over nothing"),
            (failed(&Failure::Differs(path.clone())), "not the same as the original"),
        ];
        for (told, what) in &all {
            assert!(told.contains(what) && told.contains("mic.m4a") && told.ends_with(SAFE), "{told}");
        }
        assert!(all[1].0.contains("the reason") && all[2].0.contains("the reason"));
    }

    #[test]
    fn what_a_folder_from_before_has_now() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("disk/Tmee");
        assert_eq!(left(&folder), Left::Away);
        fs::create_dir_all(&folder).unwrap();
        assert_eq!(left(&folder), Left::Nothing, "there, with nothing of Tmee in it");
        fs::create_dir(folder.join("meetings")).unwrap();
        assert_eq!(left(&folder), Left::Nothing);
        fs::create_dir(folder.join("meetings/m1")).unwrap();
        assert_eq!(left(&folder), Left::There);
        // Not to be read: nothing can be said of it but that it is not in reach.
        fs::set_permissions(folder.join("meetings"), fs::Permissions::from_mode(0o000)).unwrap();
        let told = left(&folder);
        fs::set_permissions(folder.join("meetings"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(told, Left::Away);
    }

    #[test]
    fn how_far_a_move_is_is_told_for_copying_and_then_for_comparing() {
        let progress = Progress { totals: (10, 30), ..Default::default() };
        assert_eq!(progress.now(), (false, 0, 10));
        assert!(progress.step(Step::Copied(4)));
        assert!(progress.step(Step::Copied(3)));
        assert_eq!(progress.now(), (false, 7, 10));
        assert!(progress.step(Step::Comparing));
        assert_eq!(progress.now(), (true, 0, 30));
        assert!(progress.step(Step::Compared(12)));
        assert_eq!(progress.now(), (true, 12, 30));
        progress.stop.store(true, Ordering::Release);
        assert!(!progress.step(Step::Compared(1)), "the copy is told to stop");
    }

    // ---- the move ----

    /// Two meetings with a file each, and what the old folder has.
    fn recorded(m: &Moves) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
        let one = meeting(&m.lib, MeetingStatus::Ready);
        meeting(&m.lib, MeetingStatus::Ready);
        fs::write(m.lib.meeting_dir(&one).join("mic.m4a"), vec![7; 300_000]).unwrap();
        let all = tree(&m.dir().join("Library"));
        assert!(all.len() >= 5, "{all:?}");
        all
    }

    fn stage(m: &Moves, cx: &mut TestAppContext) -> Stage {
        m.mover.read_with(cx, |mover, _| mover.stage().clone())
    }

    fn stopped(m: &Moves, cx: &mut TestAppContext) -> String {
        match stage(m, cx) {
            Stage::Stopped(why) => why,
            other => panic!("not stopped: {other:?}"),
        }
    }

    fn choose(m: &Moves, folder: &Path, cx: &mut TestAppContext) {
        m.mover.update(cx, |mover, cx| mover.choose(folder, cx));
        cx.run_until_parked();
    }

    fn confirm(m: &Moves, cx: &mut TestAppContext) {
        m.mover.update(cx, |mover, cx| mover.confirm(cx));
        cx.run_until_parked();
    }

    fn open_to_all(m: &Moves, cx: &mut TestAppContext) -> bool {
        !m.state.read_with(cx, |s, _| s.is_moving()) && !library_window::is_moving() && !m.mover.read_with(cx, |mover, _| mover.is_moving())
    }

    #[gpui_kit::test]
    fn the_recordings_move_when_the_user_says_so_and_stay_where_they_were(cx: &mut TestAppContext) {
        let m = moves(cx);
        let before = recorded(&m);
        let (old, picked) = (m.dir().join("Library"), m.dir().join("disk"));
        fs::create_dir(&picked).unwrap();

        // Looking at the folder writes nothing and closes nothing.
        m.mover.update(cx, |mover, cx| mover.choose(&picked, cx));
        assert!(matches!(stage(&m, cx), Stage::Looking(to) if to == picked.join("Tmee")));
        cx.run_until_parked();
        let Stage::Ready(plan) = stage(&m, cx) else { panic!("{:?}", stage(&m, cx)) };
        assert_eq!((plan.from.clone(), plan.to.clone(), plan.meetings, plan.there.len()), (old.clone(), picked.join("Tmee"), 2, 0));
        assert!(tree(&picked).is_empty() && open_to_all(&m, cx));

        // What only puts away how a move ended does not put away a question, or a move.
        m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        assert!(matches!(stage(&m, cx), Stage::Ready(_)));

        // The word: from here to the end nothing else may write to a meeting.
        m.mover.update(cx, |mover, cx| {
            mover.confirm(cx);
            mover.dismiss(cx);
        });
        assert!(matches!(stage(&m, cx), Stage::Moving { to, .. } if to == picked.join("Tmee")));
        assert!(m.state.read_with(cx, |s, _| s.is_moving()) && library_window::is_moving() && m.mover.read_with(cx, |mover, _| mover.is_moving()));
        assert!(matches!(m.state.update(cx, |s, _| s.start_recording()), Err(Error::Moving)));
        assert_eq!(m.lib.media_root(), m.dir.path().join("Library"), "not yet");

        cx.run_until_parked();
        let new = picked.join("Tmee");
        assert!(matches!(stage(&m, cx), Stage::Moved { from, to } if from == old && to == new), "{:?}", stage(&m, cx));
        assert_eq!(tree(&new), before, "all of it is there");
        assert_eq!(tree(&old), before, "and all of it is where it was");
        assert_eq!(m.lib.media_root(), new);
        let saved = Settings::load(&m.settings_path);
        assert_eq!((saved.media_root.as_deref(), saved.media_left_at.as_deref(), saved.media_away_at.as_deref()), (Some(new.as_path()), Some(old.as_path()), None));
        assert_eq!(m.state.read_with(cx, |s, _| s.settings().clone()), saved);
        assert!(open_to_all(&m, cx));

        // A recording made now goes to the new folder.
        m.state.update(cx, |s, _| s.start_recording()).unwrap();
        m.state.update(cx, |s, _| s.stop()).unwrap();
        m.settle(cx);
        assert_eq!(tree(&old), before);
        assert_eq!(fs::read_dir(new.join("meetings")).unwrap().count(), 3);

        m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        assert!(matches!(stage(&m, cx), Stage::Idle));
    }

    #[gpui_kit::test]
    fn the_recordings_come_back_to_the_folder_a_new_user_has(cx: &mut TestAppContext) {
        let m = moves(cx);
        let before = recorded(&m);
        let (old, new) = (m.dir().join("Library"), m.dir().join("disk/Tmee"));
        choose(&m, &m.dir().join("disk"), cx);
        confirm(&m, cx);
        m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        // One more recording, in the new folder only.
        let third = meeting(&m.lib, MeetingStatus::Ready);
        assert!(m.lib.meeting_dir(&third).starts_with(&new));
        let with_third = tree(&new);

        m.mover.update(cx, |mover, cx| mover.choose_default(cx));
        cx.run_until_parked();
        let Stage::Ready(plan) = stage(&m, cx) else { panic!("{:?}", stage(&m, cx)) };
        assert_eq!((plan.to.clone(), plan.meetings), (old.clone(), 3));
        assert!(!plan.there.is_empty(), "what is there from before is compared, not copied again");
        assert!(plan.bytes() < 300_000, "{}", plan.bytes());
        confirm(&m, cx);
        assert!(matches!(stage(&m, cx), Stage::Moved { from, to } if from == new && to == old), "{:?}", stage(&m, cx));
        assert_eq!(tree(&old), with_third);
        assert_eq!(tree(&new), with_third);
        assert_ne!(with_third, before);
        let saved = Settings::load(&m.settings_path);
        assert_eq!((saved.media_root, saved.media_left_at.as_deref()), (None, Some(new.as_path())), "no folder is named for the one a new user has");
        assert_eq!(m.lib.media_root(), old);
    }

    #[gpui_kit::test]
    fn a_library_without_recordings_moves_and_leaves_nothing_to_tell_about(cx: &mut TestAppContext) {
        let m = moves(cx);
        let new = m.dir().join("disk/Tmee");
        choose(&m, &m.dir().join("disk"), cx);
        let Stage::Ready(plan) = stage(&m, cx) else { panic!("{:?}", stage(&m, cx)) };
        assert_eq!((plan.meetings, plan.bytes()), (0, 0));
        confirm(&m, cx);
        assert!(matches!(stage(&m, cx), Stage::Moved { .. }), "{:?}", stage(&m, cx));
        assert!(new.join("meetings").is_dir());
        let saved = Settings::load(&m.settings_path);
        assert_eq!((saved.media_root.as_deref(), saved.media_left_at), (Some(new.as_path()), None));
    }

    #[gpui_kit::test]
    fn nothing_moves_while_tmee_records_saves_or_recovers(cx: &mut TestAppContext) {
        let m = moves(cx);
        let before = recorded(&m);
        let picked = m.dir().join("disk");
        let refused_with = |why: &str, m: &Moves, cx: &mut TestAppContext| {
            choose(m, &picked, cx);
            assert_eq!(stopped(m, cx), why);
            assert!(!picked.exists() && open_to_all(m, cx));
            m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        };

        m.state.update(cx, |s, _| s.start_recording()).unwrap();
        refused_with(RECORDING, &m, cx);
        m.state.update(cx, |s, _| s.pause());
        refused_with(RECORDING, &m, cx);
        m.state.update(cx, |s, _| s.stop()).unwrap();
        assert!(m.state.read_with(cx, |s, _| s.is_finishing()));
        refused_with(FINISHING, &m, cx);
        m.settle(cx);

        m.state.update(cx, |s, _| s.set_recovering(true));
        refused_with(RECOVERING, &m, cx);
        m.state.update(cx, |s, _| s.set_recovering(false));

        // Asked while nothing went on, answered while a recording runs.
        choose(&m, &picked, cx);
        assert!(matches!(stage(&m, cx), Stage::Ready(_)));
        m.state.update(cx, |s, _| s.start_recording()).unwrap();
        confirm(&m, cx);
        assert_eq!(stopped(&m, cx), RECORDING);
        assert!(!picked.exists() && open_to_all(&m, cx));
        assert!(m.state.read_with(cx, |s, _| s.status() != crate::app_state::RecorderStatus::Idle), "the recording goes on");
        m.state.update(cx, |s, _| s.stop()).unwrap();
        m.settle(cx);
        assert_eq!(Settings::load(&m.settings_path).media_root, None);
        assert!(before.keys().all(|path| m.dir().join("Library").join(path).exists()));
    }

    #[gpui_kit::test]
    fn giving_up_leaves_the_recordings_where_they_were(cx: &mut TestAppContext) {
        let m = moves(cx);
        let before = recorded(&m);
        let (old, picked) = (m.dir().join("Library"), m.dir().join("disk"));

        // While the folder is looked at, and when the question is asked.
        m.mover.update(cx, |mover, cx| {
            mover.choose(&picked, cx);
            mover.stop(cx);
        });
        cx.run_until_parked();
        assert!(matches!(stage(&m, cx), Stage::Idle), "{:?}", stage(&m, cx));
        choose(&m, &picked, cx);
        m.mover.update(cx, |mover, cx| mover.stop(cx));
        assert!(matches!(stage(&m, cx), Stage::Idle));
        confirm(&m, cx);
        assert!(matches!(stage(&m, cx), Stage::Idle), "a word that comes late starts nothing");
        assert!(!picked.exists());

        // While it copies: it ends at the next piece.
        choose(&m, &picked, cx);
        m.mover.update(cx, |mover, cx| {
            mover.confirm(cx);
            mover.stop(cx);
            // No other folder is looked at before this one is done with.
            mover.choose(&old.join(".."), cx);
            assert!(mover.is_moving());
        });
        cx.run_until_parked();
        assert_eq!(stopped(&m, cx), failed(&Failure::Stopped));
        assert_eq!(tree(&old), before);
        assert!(tree(&picked).values().all(|file| file.is_none()), "no file that is not whole is left: {:?}", tree(&picked).keys());
        assert_eq!(m.lib.media_root(), m.dir.path().join("Library"));
        assert_eq!(Settings::load(&m.settings_path).media_root, None);
        assert!(open_to_all(&m, cx));

        // What says how it ended is put away by the user, not by a move that is asked for.
        m.mover.update(cx, |mover, cx| mover.stop(cx));
        assert!(matches!(stage(&m, cx), Stage::Stopped(_)));
        m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        assert!(matches!(stage(&m, cx), Stage::Idle));
        // And the next try goes through.
        choose(&m, &picked, cx);
        confirm(&m, cx);
        assert!(matches!(stage(&m, cx), Stage::Moved { .. }), "{:?}", stage(&m, cx));
        assert_eq!(tree(&picked.join("Tmee")), before);
    }

    #[gpui_kit::test]
    fn a_folder_that_cannot_take_the_recordings_is_refused_or_fails_and_nothing_changes(cx: &mut TestAppContext) {
        let m = moves(cx);
        let before = recorded(&m);
        let (old, picked) = (m.dir().join("Library"), m.dir().join("disk"));
        let unchanged = |m: &Moves, cx: &mut TestAppContext| {
            assert_eq!(tree(&old), before);
            assert_eq!(m.lib.media_root(), m.dir.path().join("Library"));
            assert_eq!(Settings::load(&m.settings_path).media_root, None);
            assert!(open_to_all(m, cx));
            m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        };

        // The folder they are in, and one inside it.
        choose(&m, &old, cx);
        assert_eq!(stopped(&m, cx), refused(&Refusal::SamePlace));
        unchanged(&m, cx);
        choose(&m, &old.join("meetings"), cx);
        assert_eq!(stopped(&m, cx), refused(&Refusal::SamePlace));
        unchanged(&m, cx);

        // Somebody's file under the name of a recording.
        let name = before.iter().find(|(path, file)| file.is_some() && path.ends_with("system.caf")).unwrap().0.clone();
        fs::create_dir_all(picked.join("Tmee").join(&name).parent().unwrap()).unwrap();
        fs::write(picked.join("Tmee").join(&name), b"somebody's own").unwrap();
        choose(&m, &picked, cx);
        assert_eq!(stopped(&m, cx), refused(&Refusal::Conflict(picked.join("Tmee").join(&name))));
        assert_eq!(fs::read(picked.join("Tmee").join(&name)).unwrap(), b"somebody's own");
        unchanged(&m, cx);
        fs::remove_dir_all(&picked).unwrap();

        // It appears after the question was asked: the folder is looked at again at the word.
        choose(&m, &picked, cx);
        assert!(matches!(stage(&m, cx), Stage::Ready(_)));
        fs::create_dir_all(picked.join("Tmee").join(&name).parent().unwrap()).unwrap();
        fs::write(picked.join("Tmee").join(&name), b"somebody's own").unwrap();
        confirm(&m, cx);
        assert_eq!(stopped(&m, cx), refused(&Refusal::Conflict(picked.join("Tmee").join(&name))));
        unchanged(&m, cx);
        fs::remove_dir_all(&picked).unwrap();

        // A folder that takes nothing: the copy fails, and says that nothing was lost.
        choose(&m, &picked, cx);
        fs::create_dir(&picked).unwrap();
        fs::set_permissions(&picked, fs::Permissions::from_mode(0o555)).unwrap();
        confirm(&m, cx);
        fs::set_permissions(&picked, fs::Permissions::from_mode(0o755)).unwrap();
        let why = stopped(&m, cx);
        assert!(why.contains("couldn't write") && why.ends_with(SAFE), "{why}");
        assert!(tree(&picked).is_empty());
        unchanged(&m, cx);
    }

    #[gpui_kit::test]
    fn a_copy_that_cannot_be_written_down_as_the_library_is_not_used(cx: &mut TestAppContext) {
        let m = moves(cx);
        let before = recorded(&m);
        let (old, picked) = (m.dir().join("Library"), m.dir().join("disk"));
        choose(&m, &picked, cx);
        // The settings cannot be written: a folder is where their temporary file goes.
        fs::create_dir(m.settings_path.with_extension("json.tmp")).unwrap();
        confirm(&m, cx);
        let why = stopped(&m, cx);
        assert!(why.contains("couldn't save where the recordings are now") && why.ends_with(SAFE), "{why}");
        assert_eq!(m.lib.media_root(), m.dir.path().join("Library"), "the library is where the next launch looks for it");
        assert_eq!(tree(&old), before);
        assert_eq!(tree(&picked.join("Tmee")), before, "the copy is whole, for a later try");
        assert!(open_to_all(&m, cx));

        // That try copies nothing again.
        fs::remove_dir(m.settings_path.with_extension("json.tmp")).unwrap();
        m.mover.update(cx, |mover, cx| mover.dismiss(cx));
        choose(&m, &picked, cx);
        let Stage::Ready(plan) = stage(&m, cx) else { panic!("{:?}", stage(&m, cx)) };
        assert!(plan.bytes() < 300_000 && !plan.there.is_empty(), "{plan:?}");
        confirm(&m, cx);
        assert!(matches!(stage(&m, cx), Stage::Moved { .. }));
        assert_eq!(m.lib.media_root(), picked.join("Tmee"));
    }

    #[gpui_kit::test]
    fn a_folder_with_recordings_of_tmee_is_come_back_to_as_it_is(cx: &mut TestAppContext) {
        let m = moves(cx);
        // The disk was away, and Tmee went on with the folder a new user has.
        let away = m.dir().join("disk/Tmee");
        fs::create_dir_all(away.join("meetings/earlier")).unwrap();
        fs::write(away.join("meetings/earlier/system.m4a"), b"an earlier recording").unwrap();
        m.state.update(cx, |s, _| s.moved_recordings(&m.dir().join("Library"), None, None)).unwrap();
        Settings { media_away_at: Some(away.clone()), ..Settings::default() }.save(&m.settings_path).unwrap();
        let m = super::test_support::moves_in(m.dir, m.lib, cx);
        let newer = recorded(&m);

        // The disk is back, and its folder is chosen again: no folder of Tmee's own inside it.
        choose(&m, &away, cx);
        let Stage::Ready(plan) = stage(&m, cx) else { panic!("{:?}", stage(&m, cx)) };
        assert_eq!(plan.to, away);
        confirm(&m, cx);
        assert!(matches!(stage(&m, cx), Stage::Moved { .. }), "{:?}", stage(&m, cx));
        let all = tree(&away);
        assert_eq!(all.get(Path::new("meetings/earlier/system.m4a")), Some(&Some(b"an earlier recording".to_vec())));
        assert!(newer.iter().all(|(path, file)| all.get(path) == Some(file)), "the newer recordings are with the earlier ones");
        let saved = Settings::load(&m.settings_path);
        assert_eq!((saved.media_root.as_deref(), saved.media_away_at, saved.media_left_at), (Some(away.as_path()), None, Some(m.dir().join("Library"))));
    }
}
