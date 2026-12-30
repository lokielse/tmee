//! Copies the folder the recordings are in to another place and compares the copy with the
//! original, for a library that is to live somewhere else (design §6.8).
//!
//! Nothing is ever removed from the place it copies from, and nothing there is written. At the
//! new place it removes only what it wrote itself and could not finish or could not confirm. The
//! caller switches to the new place after `run` returned `Ok`, and not otherwise.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The folder below a media root that holds one folder per meeting.
pub const MEETINGS: &str = "meetings";

/// The files of a meeting that are written again from the database whenever something changes.
/// One at the new place that says something else is an older state, and is replaced; any other
/// file that differs is somebody's recording and is never written over.
const SNAPSHOTS: [&str; 3] = ["meeting.json", "transcript.json", "summary.json"];

/// What the Finder writes into a folder that is looked at: how its window looks, nothing of a
/// recording. It comes and changes at any time, so it is neither copied nor watched.
const FINDERS: &str = ".DS_Store";

/// What is added to the name of a file while it is copied. A file with such a name at the new
/// place is a copy that was not finished.
const PARTIAL: &str = ".tmee-copy";

const CHUNK: usize = 1 << 20;

/// Room that must stay on the disk beyond what is copied.
pub const SPARE: u64 = 64 << 20;

/// A file as a path below both media roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub bytes: u64,
}

/// What a move does. Made by `plan` without writing anything, carried out by `run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The media root now.
    pub from: PathBuf,
    /// The media root then.
    pub to: PathBuf,
    /// The folders to have at the new place, parents first.
    pub folders: Vec<PathBuf>,
    /// The files to copy.
    pub copy: Vec<Entry>,
    /// The files that are at the new place already with the same length: they are compared with
    /// the originals, not copied.
    pub there: Vec<Entry>,
    /// How many meetings have a folder at the old place.
    pub meetings: usize,
    /// What is neither a file nor a folder (a link, for one) and is not copied.
    pub left_out: usize,
}

impl Plan {
    /// The bytes that are copied.
    pub fn bytes(&self) -> u64 {
        self.copy.iter().map(|e| e.bytes).sum()
    }

    /// The bytes that are compared afterwards: the copies, and what was there already.
    pub fn compared(&self) -> u64 {
        self.bytes() + self.there.iter().map(|e| e.bytes).sum::<u64>()
    }
}

/// Why a move is not even started. Nothing was written.
#[derive(Debug)]
pub enum Refusal {
    /// The new place is the old one, or inside it.
    SamePlace,
    /// The old place cannot be read.
    Unreadable { path: PathBuf, error: io::Error },
    /// The new place is not a folder, or what leads to it cannot be looked at.
    Unusable { path: PathBuf, error: io::Error },
    /// Something else is at the new place under the name of a recording.
    Conflict(PathBuf),
    /// The disk of the new place has not enough room.
    NoSpace { needed: u64, free: u64 },
}

/// Why a move that was started did not finish. The old place is as it was; the new one has the
/// copies that were finished, which the next `plan` finds and does not copy again.
#[derive(Debug)]
pub enum Failure {
    /// The caller said stop.
    Stopped,
    /// A file at the old place is not as it was when the move was planned.
    Changed(PathBuf),
    /// Reading the old place failed.
    Read { path: PathBuf, error: io::Error },
    /// Writing or reading the new place failed: it is full, gone, or not allowed.
    Write { path: PathBuf, error: io::Error },
    /// Something else appeared at the new place under the name of a recording.
    Conflict(PathBuf),
    /// A file at the new place is not the same as the original.
    Differs(PathBuf),
}

/// What `run` tells while it works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// So many more bytes are at the new place.
    Copied(u64),
    /// Everything is copied; from here the new place is compared with the old one.
    Comparing,
    /// So many more bytes were found the same.
    Compared(u64),
}

/// `path` with the links in the part of it that exists resolved, so that two ways to write the
/// same place are known as one.
pub fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut known = path;
    loop {
        if let Ok(real) = known.canonicalize() {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (known.parent(), known.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                known = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// The bytes free for this user on the disk `path` is or will be on.
pub fn free_space(path: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt as _;
    // What exists of the path is on the disk the rest will be on.
    let mut known = path;
    while !known.exists() {
        known = known.parent().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    }
    let c = std::ffi::CString::new(known.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is a NUL-terminated path and `stat` is room for one `statvfs`.
    if unsafe { libc::statvfs(c.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `statvfs` returned 0, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    // Which numbers these are differs from system to system.
    #[allow(clippy::unnecessary_cast)]
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

/// Looks at both places and says what a move from `from` to `to` would do. Writes nothing.
pub fn plan(from: &Path, to: &Path) -> Result<Plan, Refusal> {
    plan_with(from, to, free_space)
}

/// `plan`, with what says how much room a disk has.
pub fn plan_with(from: &Path, to: &Path, free: impl Fn(&Path) -> io::Result<u64>) -> Result<Plan, Refusal> {
    let (from, to) = (real(from), real(to));
    // Inside the old place the copy would be copied again, without end.
    if to.starts_with(&from) || inside(&to, &from) {
        return Err(Refusal::SamePlace);
    }
    match fs::symlink_metadata(&to) {
        Ok(m) if !m.is_dir() => return Err(Refusal::Unusable { path: to, error: io::Error::from(io::ErrorKind::NotADirectory) }),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(Refusal::Unusable { path: to, error: e }),
        _ => {}
    }
    // The folder of meetings at the new place may be the old one by a link below the new place.
    if identical(&from.join(MEETINGS), &to.join(MEETINGS)) {
        return Err(Refusal::SamePlace);
    }
    let mut plan = Plan { from, to, folders: vec![MEETINGS.into()], copy: Vec::new(), there: Vec::new(), meetings: 0, left_out: 0 };
    match fs::read_dir(plan.from.join(MEETINGS)) {
        Ok(_) => scan(Path::new(MEETINGS), &mut plan)?,
        // No recording was ever made: there is nothing to copy.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(Refusal::Unreadable { path: plan.from.join(MEETINGS), error }),
    }
    let needed = plan.bytes();
    if needed > 0 {
        let free = free(&plan.to).map_err(|error| Refusal::Unusable { path: plan.to.clone(), error })?;
        if free < needed.saturating_add(SPARE) {
            return Err(Refusal::NoSpace { needed, free });
        }
    }
    Ok(plan)
}

/// Whether `a` and `b` are one file or folder on one disk, whatever names lead to them. Resolving
/// links does not find all of those: macOS shows the data of the startup disk a second time below
/// `/System/Volumes/Data`. A move to the old place under another name would find every file
/// there already and the same, and then call the only copy of the recordings one to remove.
fn identical(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// Whether `path`, or the part of it that exists, is `folder` or inside it.
fn inside(path: &Path, folder: &Path) -> bool {
    path.ancestors().any(|p| identical(p, folder))
}

/// Adds what is in `folder` (a path below the roots) to `plan`, in the order of the names.
fn scan(folder: &Path, plan: &mut Plan) -> Result<(), Refusal> {
    let unreadable = |path: PathBuf| move |error| Refusal::Unreadable { path, error };
    let at = plan.from.join(folder);
    let mut names = Vec::new();
    for entry in fs::read_dir(&at).map_err(unreadable(at.clone()))? {
        names.push(entry.map_err(unreadable(at.clone()))?.file_name());
    }
    names.sort();
    for name in names {
        let path = folder.join(&name);
        let (old, new) = (plan.from.join(&path), plan.to.join(&path));
        if name == FINDERS {
            continue;
        }
        let kind = fs::symlink_metadata(&old).map_err(unreadable(old.clone()))?;
        // A copy that was not finished is not at the old place, unless it is itself an old new
        // place: such a file is nobody's recording.
        if name.to_string_lossy().ends_with(PARTIAL) {
            plan.left_out += 1;
        } else if kind.is_dir() {
            match fs::symlink_metadata(&new) {
                Ok(m) if !m.is_dir() => return Err(Refusal::Conflict(new)),
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(Refusal::Unusable { path: new, error: e }),
                Ok(_) if identical(&old, &new) => return Err(Refusal::SamePlace),
                _ => {}
            }
            if folder == Path::new(MEETINGS) {
                plan.meetings += 1;
            }
            plan.folders.push(path.clone());
            scan(&path, plan)?;
        } else if kind.is_file() {
            let entry = Entry { path, bytes: kind.len() };
            let snapshot = SNAPSHOTS.iter().any(|s| name == *s);
            match fs::symlink_metadata(&new) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => plan.copy.push(entry),
                Err(e) => return Err(Refusal::Unusable { path: new, error: e }),
                Ok(m) if !m.is_file() => return Err(Refusal::Conflict(new)),
                // Small, and wrong as soon as anything about the meeting changed: always written.
                Ok(_) if snapshot => plan.copy.push(entry),
                Ok(m) if m.len() == entry.bytes => plan.there.push(entry),
                Ok(_) => return Err(Refusal::Conflict(new)),
            }
        } else {
            plan.left_out += 1;
        }
    }
    Ok(())
}

fn partial(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(PARTIAL);
    name.into()
}

/// Carries out `plan`: copies, then compares every file at the new place with its original, byte
/// for byte. `on` is told how it goes and answers whether to go on.
///
/// `Ok` means that everything the plan names is at the new place and the same as at the old one,
/// and that the old place has nothing the plan does not name.
pub fn run(plan: &Plan, on: &mut dyn FnMut(Step) -> bool) -> Result<(), Failure> {
    let write = |path: &Path| {
        let path = path.to_owned();
        move |error| Failure::Write { path, error }
    };
    for folder in &plan.folders {
        let at = plan.to.join(folder);
        fs::create_dir_all(&at).map_err(write(&at))?;
    }
    for entry in &plan.copy {
        let (old, new) = (plan.from.join(&entry.path), plan.to.join(&entry.path));
        let unfinished = partial(&new);
        let copied = copy(&old, &new, &unfinished, entry, on);
        if copied.is_err() {
            // Ours, and of no use to anybody.
            let _ = fs::remove_file(&unfinished);
        }
        copied?;
    }
    if !on(Step::Comparing) {
        return Err(Failure::Stopped);
    }
    for (entry, ours) in plan.copy.iter().map(|e| (e, true)).chain(plan.there.iter().map(|e| (e, false))) {
        let (old, new) = (plan.from.join(&entry.path), plan.to.join(&entry.path));
        // What was left of an earlier try next to a file that was finished.
        let _ = fs::remove_file(partial(&new));
        let compared = compare(&old, &new, entry, on);
        if matches!(compared, Err(Failure::Differs(_) | Failure::Changed(_))) && ours {
            // A copy that is wrong must not be taken for the recording later, and one of what is
            // no more would stand in the way of the next try. What was there before this move is
            // not ours to remove.
            let _ = fs::remove_file(&new);
        }
        compared?;
    }
    settled(plan)
}

/// Looks at the old place once more: what is there must be what the plan names, no more and no
/// less. A file that was made there while the move ran (a recording that was still being
/// encoded, for one) is not at the new place, and a move that left it behind must not count.
fn settled(plan: &Plan) -> Result<(), Failure> {
    let mut files: HashMap<&Path, u64> = plan.copy.iter().chain(&plan.there).map(|e| (e.path.as_path(), e.bytes)).collect();
    let folders: HashSet<&Path> = plan.folders.iter().map(PathBuf::as_path).collect();
    let mut left_out = 0;
    match fs::symlink_metadata(plan.from.join(MEETINGS)) {
        // No recording was ever made, or all of it went away: what the plan names is then gone.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => look_again(Path::new(MEETINGS), plan, &mut files, &folders, &mut left_out)?,
    }
    if let Some(gone) = files.keys().min() {
        return Err(Failure::Changed(plan.from.join(gone)));
    }
    if left_out != plan.left_out {
        return Err(Failure::Changed(plan.from.join(MEETINGS)));
    }
    Ok(())
}

/// Takes from `files` what `folder` (a path below the roots) has at the old place, as the plan
/// knows it; anything else there is a change.
fn look_again(folder: &Path, plan: &Plan, files: &mut HashMap<&Path, u64>, folders: &HashSet<&Path>, left_out: &mut usize) -> Result<(), Failure> {
    let read = |path: PathBuf| move |error| Failure::Read { path, error };
    let at = plan.from.join(folder);
    for entry in fs::read_dir(&at).map_err(read(at.clone()))? {
        let name = entry.map_err(read(at.clone()))?.file_name();
        if name == FINDERS {
            continue;
        }
        let path = folder.join(&name);
        let old = plan.from.join(&path);
        let kind = fs::symlink_metadata(&old).map_err(read(old.clone()))?;
        if name.to_string_lossy().ends_with(PARTIAL) {
            *left_out += 1;
        } else if kind.is_dir() {
            if !folders.contains(path.as_path()) {
                return Err(Failure::Changed(old));
            }
            look_again(&path, plan, files, folders, left_out)?;
        } else if kind.is_file() {
            if files.remove(path.as_path()) != Some(kind.len()) {
                return Err(Failure::Changed(old));
            }
        } else {
            *left_out += 1;
        }
    }
    Ok(())
}

/// Copies `old` to `unfinished` and gives it the name `new` once all of it is on the disk.
fn copy(old: &Path, new: &Path, unfinished: &Path, entry: &Entry, on: &mut dyn FnMut(Step) -> bool) -> Result<(), Failure> {
    let read = |error| Failure::Read { path: old.to_owned(), error };
    let write = |error| Failure::Write { path: new.to_owned(), error };
    let mut source = File::open(old).map_err(read)?;
    if source.metadata().map_err(read)?.len() != entry.bytes {
        return Err(Failure::Changed(old.to_owned()));
    }
    let mut target = File::create(unfinished).map_err(write)?;
    let mut buffer = vec![0; CHUNK];
    let mut copied = 0;
    loop {
        let n = source.read(&mut buffer).map_err(read)?;
        if n == 0 {
            break;
        }
        target.write_all(&buffer[..n]).map_err(write)?;
        copied += n as u64;
        if !on(Step::Copied(n as u64)) {
            return Err(Failure::Stopped);
        }
    }
    if copied != entry.bytes {
        return Err(Failure::Changed(old.to_owned()));
    }
    // On the disk before it gets its name: a file with the name of a recording is whole.
    target.sync_all().map_err(write)?;
    drop(target);
    match fs::symlink_metadata(new) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(write(e)),
        // The older state of what the database writes again anyway.
        Ok(m) if m.is_file() && new.file_name().is_some_and(|name| SNAPSHOTS.iter().any(|s| name == *s)) => {}
        Ok(_) => return Err(Failure::Conflict(new.to_owned())),
    }
    fs::rename(unfinished, new).map_err(write)?;
    // The name is on the disk too, where the disk can do that.
    if let Some(folder) = new.parent().and_then(|p| File::open(p).ok()) {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// Reads both files and says whether `new` is the same as `old`.
fn compare(old: &Path, new: &Path, entry: &Entry, on: &mut dyn FnMut(Step) -> bool) -> Result<(), Failure> {
    let read = |error| Failure::Read { path: old.to_owned(), error };
    let write = |error| Failure::Write { path: new.to_owned(), error };
    let mut source = File::open(old).map_err(read)?;
    let mut target = File::open(new).map_err(write)?;
    from_the_disk(&target);
    if source.metadata().map_err(read)?.len() != entry.bytes {
        return Err(Failure::Changed(old.to_owned()));
    }
    if target.metadata().map_err(write)?.len() != entry.bytes {
        return Err(Failure::Differs(new.to_owned()));
    }
    let (mut a, mut b) = (vec![0; CHUNK], vec![0; CHUNK]);
    loop {
        let n = read_full(&mut source, &mut a).map_err(read)?;
        let m = read_full(&mut target, &mut b).map_err(write)?;
        if n != m || a[..n] != b[..m] {
            return Err(Failure::Differs(new.to_owned()));
        }
        if n == 0 {
            return Ok(());
        }
        if !on(Step::Compared(n as u64)) {
            return Err(Failure::Stopped);
        }
    }
}

/// Fills `buffer` unless the file ends before; how much was read.
fn read_full(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Asks for what is on the disk instead of what the system remembers having written there, so
/// that the comparison is with the copy and not with a memory of it.
fn from_the_disk(file: &File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: the descriptor is open for as long as `file` is borrowed; the call changes how
        // it is read and nothing else. Where it is refused, reading goes through the cache.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = file;
}
