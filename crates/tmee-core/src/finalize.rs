//! Finalization (CAF → AAC) and crash recovery.
//!
//! Finalize rule: each registered audio track whose file is `<kind>.caf` is encoded to
//! `<kind>.m4a`. The result is accepted only if its playable duration is within 1 % of the CAF's
//! (never less than [`MIN_TOLERANCE_MS`], one AAC packet, for very short tracks). The `.m4a` is
//! fsynced, then the track record is pointed at it, and only after that is the CAF deleted. If the
//! store update fails, the store is re-read and the file it points at is never deleted. A record on
//! `.m4a` with its CAF still present (interrupted before the delete) is verified again: a matching
//! `.m4a` lets the CAF go; a damaged one is deleted, the record goes back to the CAF and it is
//! encoded again. Any encoder failure
//! (error or wrong duration) keeps the CAF as the track's file (it is playable), deletes the bad
//! `.m4a` and is logged; it never fails the meeting. An empty CAF is kept as is.
//!
//! Recovery rule: at launch meetings still `Recording` (crash, power loss) or `Finalizing` (stopped
//! cleanly, but the app quit or crashed before encoding finished) were interrupted. Recovery runs in
//! two phases so recording never waits for encoding:
//! - Phase 1 (`scan_interrupted`, must finish before any recording starts, since a new meeting is
//!   `Recording` too): for each meeting, CAFs on disk but missing from the store are registered with
//!   offset 0 and the format from their header (tracks registered at their first frame keep their
//!   real offset); a `screen.mp4` is registered if playable and not registered yet, otherwise the
//!   meeting is marked as having no video (the file is kept: recovery never deletes user data). The
//!   duration is the one measured at stop, else the longest audio track (CAF header + file size).
//!   Its live transcript, if any, is written to `transcript.json` (a failure is only logged). The
//!   meeting is finished; one that was `Recording` is marked `Recovered`, one that was
//!   `Finalizing` keeps that status.
//! - Phase 2 (`Recovery::finish`, may run while recording): the meetings found in phase 1, and only
//!   those, are encoded like above. A `Recovered` one keeps its status; a `Finalizing` one is
//!   finalized to `Ready`, as if the app had never quit.

use std::path::Path;
use std::sync::Arc;

use tmee_capture::caf::read_caf_info;
use tmee_model::{MeetingId, MeetingStatus, TrackKind};
use tmee_store::{Library, TrackRecord};

use crate::{Error, Result};

/// Accepted duration difference for very short tracks: one AAC packet (1024 frames) at 48 kHz.
pub const MIN_TOLERANCE_MS: u64 = 25;

const AUDIO_KINDS: [TrackKind; 2] = [TrackKind::System, TrackKind::Mic];
const SCREEN_FILE: &str = "screen.mp4";

/// Encodes finished audio tracks. Implementations must be callable from a background thread.
pub trait Encoder: Send + Sync {
    /// Encodes the 16-bit PCM CAF `src` (`channels` channels) to `dst`, replacing it.
    fn encode(&self, src: &Path, dst: &Path, channels: u16) -> Result<()>;

    /// Playable duration of a media file, `None` if missing or unreadable. Used to verify encoder
    /// output and to probe a recovered `screen.mp4`. Lives here (rather than the finalizer calling
    /// the platform probe) so tests can fake both without real media. Default: the platform probe
    /// (`AVURLAsset` on macOS, `None` elsewhere).
    fn duration_ms(&self, path: &Path) -> Option<u64> {
        platform_duration_ms(path)
    }
}

#[cfg(target_os = "macos")]
fn platform_duration_ms(path: &Path) -> Option<u64> {
    tmee_capture::macos::media_duration_ms(path)
}

#[cfg(not(target_os = "macos"))]
fn platform_duration_ms(_path: &Path) -> Option<u64> {
    None
}

/// AAC through TmeeKit (`AVAudioFile`): 96 kbps stereo, 64 kbps mono. Defined here rather than in
/// `tmee-capture` because `Encoder` belongs to this crate.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, Default)]
pub struct AacEncoder;

#[cfg(target_os = "macos")]
impl Encoder for AacEncoder {
    fn encode(&self, src: &Path, dst: &Path, channels: u16) -> Result<()> {
        let bitrate = tmee_capture::macos::aac_bitrate(channels);
        tmee_capture::macos::encode_aac(src, dst, bitrate)?;
        Ok(())
    }
}

/// The production encoder of this platform, if any (`None`: the CAFs stay the final media).
pub fn default_encoder() -> Option<Arc<dyn Encoder>> {
    #[cfg(target_os = "macos")]
    return Some(Arc::new(AacEncoder));
    #[cfg(not(target_os = "macos"))]
    return None;
}

pub struct Finalizer {
    lib: Library,
    enc: Arc<dyn Encoder>,
}

impl Finalizer {
    pub fn new(lib: Library, enc: Arc<dyn Encoder>) -> Finalizer {
        Finalizer { lib, enc }
    }

    /// Encodes the meeting's CAF tracks (see the module docs), then sets status `Ready`.
    /// Synchronous; may take a while for long meetings, so run it on a background thread.
    /// Encoder failures are logged, not returned; `Err` means the store failed (the status is still
    /// set to `Ready` when possible, since the files on disk are playable either way).
    pub fn finalize(&self, id: &MeetingId) -> Result<()> {
        self.finalize_skipping(id, &[])
    }

    /// Like `finalize`, but the tracks in `skip` keep their file as is (e.g. a CAF whose writer
    /// failed: valid up to the failure, not worth an encode on a disk that just failed).
    pub fn finalize_skipping(&self, id: &MeetingId, skip: &[TrackKind]) -> Result<()> {
        let r = self.encode_tracks(id, skip);
        self.lib.set_status(id, MeetingStatus::Ready)?;
        r
    }

    /// Encodes every audio track still stored as CAF, except those in `skip`. Leaves the status alone.
    fn encode_tracks(&self, id: &MeetingId, skip: &[TrackKind]) -> Result<()> {
        let dir = self.lib.meeting_dir(id);
        for t in self.lib.tracks(id)? {
            if !AUDIO_KINDS.contains(&t.kind) || skip.contains(&t.kind) {
                continue;
            }
            let caf_name = format!("{}.caf", t.kind.as_str());
            let m4a_name = format!("{}.m4a", t.kind.as_str());
            let (caf, m4a) = (dir.join(&caf_name), dir.join(&m4a_name));
            if t.file_name == m4a_name {
                if !caf.exists() {
                    continue;
                }
                // Interrupted between the store update and the CAF delete. The m4a was verified,
                // but power loss may still have lost data the disk never got: check it again.
                match read_caf_info(&caf) {
                    Err(e) => {
                        eprintln!("tmee: finalize {id}: cannot read leftover {caf_name} ({e}); keeping both files");
                        continue;
                    }
                    Ok(info) if self.duration_matches(&m4a, info.duration_ms()) => {
                        remove_if_exists(&caf);
                        continue;
                    }
                    Ok(_) => {
                        eprintln!("tmee: finalize {id}: {m4a_name} is damaged; restoring {caf_name}");
                        self.lib.update_track_file(id, t.kind, &caf_name)?;
                        remove_if_exists(&m4a);
                        // Falls through: encode it again.
                    }
                }
            } else if t.file_name != caf_name {
                continue;
            }
            self.encode_track(id, t.kind, &caf, &m4a, &m4a_name)?;
        }
        Ok(())
    }

    /// True when `path` plays for `expected_ms` within the tolerance (1 %, at least `MIN_TOLERANCE_MS`).
    fn duration_matches(&self, path: &Path, expected_ms: u64) -> bool {
        let tolerance = (expected_ms / 100).max(MIN_TOLERANCE_MS);
        self.enc.duration_ms(path).is_some_and(|d| d.abs_diff(expected_ms) <= tolerance)
    }

    /// `Err` only for a store failure; encoder problems are logged and keep the CAF.
    fn encode_track(&self, id: &MeetingId, track: TrackKind, caf: &Path, m4a: &Path, m4a_name: &str) -> Result<()> {
        let kind = track.as_str();
        let info = match read_caf_info(caf) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("tmee: finalize {id}: cannot read {kind}.caf ({e}); keeping it");
                return Ok(());
            }
        };
        if info.frames == 0 {
            return Ok(());
        }
        let expected = info.duration_ms();
        remove_if_exists(m4a); // a partial output from an interrupted earlier run
        let verified = self
            .enc
            .encode(caf, m4a, info.channels)
            .and_then(|_| match self.duration_matches(m4a, expected) {
                true => Ok(()),
                false => Err(Error::Invalid(format!("encoded duration {:?} ms, expected {expected} ms", self.enc.duration_ms(m4a)))),
            })
            // Durable before the store points at it, so a power loss cannot leave the record on a
            // truncated file.
            .and_then(|_| Ok(std::fs::File::open(m4a)?.sync_all()?));
        if let Err(e) = verified {
            eprintln!("tmee: finalize {id}: encoding {kind} failed ({e}); keeping the CAF");
            remove_if_exists(m4a);
            return Ok(());
        }
        if let Err(e) = self.lib.update_track_file(id, track, m4a_name) {
            // Decide by what the store actually says: never delete the file the record points at.
            let points_to_m4a = self
                .lib
                .tracks(id)
                .map(|ts| ts.iter().any(|x| x.kind == track && x.file_name == m4a_name))
                .unwrap_or(true);
            if !points_to_m4a {
                remove_if_exists(m4a);
            }
            return Err(e.into());
        }
        remove_if_exists(caf);
        Ok(())
    }
}

fn remove_if_exists(p: &Path) {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => eprintln!("tmee: cannot remove {}: {e}", p.display()),
        _ => {}
    }
}

/// Meetings found by phase 1 of the recovery (see the module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Interrupted while recording; now `Recovered`.
    pub recovered: Vec<MeetingId>,
    /// Stopped cleanly but not finalized; still `Finalizing` until `finish` makes them `Ready`.
    pub unfinished: Vec<MeetingId>,
}

impl Recovery {
    /// Phase 2: encodes the meetings found in phase 1. Slow; run it on a background thread. It may
    /// run while a new recording is going on. Failures are logged.
    pub fn finish(&self, f: &Finalizer) {
        for id in &self.recovered {
            // Recovered and playable already; an encoding problem only leaves CAFs behind.
            if let Err(e) = f.encode_tracks(id, &[]) {
                eprintln!("tmee: recovered meeting {id} was not encoded: {e}");
            }
        }
        for id in &self.unfinished {
            if let Err(e) = f.finalize(id) {
                eprintln!("tmee: cannot finish meeting {id}: {e}");
            }
        }
    }
}

/// Phase 1 of the recovery (see the module docs): fast, no encoding. Call once at launch and let it
/// finish before any recording starts. A meeting that fails is logged and skipped.
pub fn scan_interrupted(lib: &Library, f: &Finalizer) -> Result<Recovery> {
    scan_interrupted_except(lib, f, &|_| false)
}

/// `scan_interrupted` for a library that may run without the folder some of its recordings are
/// in (a disk that is not connected). A meeting `out_of_reach` says yes to is left as it is, to be
/// recovered at a launch that finds its files: finishing it now would write down a recording of
/// no length.
pub fn scan_interrupted_except(lib: &Library, f: &Finalizer, out_of_reach: &dyn Fn(&MeetingId) -> bool) -> Result<Recovery> {
    let mut out = Recovery::default();
    let interrupted = |status| -> Result<Vec<tmee_store::Meeting>> {
        let mut found = lib.meetings_with_status(status)?;
        found.retain(|m| {
            let left = out_of_reach(&m.id);
            if left {
                eprintln!("tmee: meeting {} is not recovered now: its files are not in the folder for the recordings", m.id);
            }
            !left
        });
        Ok(found)
    };
    for m in interrupted(MeetingStatus::Recording)? {
        match recover_one(lib, f, &m) {
            Ok(()) => out.recovered.push(m.id),
            Err(e) => eprintln!("tmee: cannot recover meeting {}: {e}", m.id),
        }
    }
    for m in interrupted(MeetingStatus::Finalizing)? {
        match recover_one(lib, f, &m) {
            Ok(()) => out.unfinished.push(m.id),
            Err(e) => eprintln!("tmee: cannot recover meeting {}: {e}", m.id),
        }
    }
    Ok(out)
}

/// Both recovery phases in one call (tests, tools). The app runs them separately.
pub fn recover_interrupted(lib: &Library, f: &Finalizer) -> Result<Recovery> {
    let r = scan_interrupted(lib, f)?;
    r.finish(f);
    Ok(r)
}

/// Phase 1 for one meeting: registers what is on disk and finishes it.
fn recover_one(lib: &Library, f: &Finalizer, m: &tmee_store::Meeting) -> Result<()> {
    let dir = lib.meeting_dir(&m.id);
    let tracks = lib.tracks(&m.id)?;
    let registered = |k: TrackKind| tracks.iter().any(|t| t.kind == k);
    let mut duration_ms = 0u64;
    for kind in AUDIO_KINDS {
        let caf = dir.join(format!("{}.caf", kind.as_str()));
        let info = read_caf_info(&caf).ok();
        let dur = match &info {
            Some(i) => Some(i.duration_ms()),
            // Already encoded before the crash.
            None => tracks
                .iter()
                .find(|t| t.kind == kind)
                .filter(|t| t.file_name.ends_with(".m4a"))
                .and_then(|t| f.enc.duration_ms(&dir.join(&t.file_name))),
        };
        duration_ms = duration_ms.max(dur.unwrap_or(0));
        if let Some(i) = info.filter(|_| !registered(kind)) {
            let rec = TrackRecord {
                kind,
                file_name: format!("{}.caf", kind.as_str()),
                start_offset_ms: 0,
                sample_rate: i.sample_rate,
                channels: i.channels,
            };
            lib.add_track(&m.id, rec)?;
        }
    }
    if !registered(TrackKind::Screen) {
        let screen = dir.join(SCREEN_FILE);
        let playable = screen.exists() && f.enc.duration_ms(&screen).is_some_and(|d| d > 0);
        if playable {
            let rec = TrackRecord { kind: TrackKind::Screen, file_name: SCREEN_FILE.into(), start_offset_ms: 0, sample_rate: 0, channels: 0 };
            lib.add_track(&m.id, rec)?;
        } else if m.has_video {
            lib.clear_video(&m.id)?;
        }
    }
    // A meeting interrupted while finalizing keeps the duration measured at stop.
    let duration_ms = m.duration_ms.unwrap_or(duration_ms);
    let ended_at = m.ended_at.unwrap_or(m.started_at + duration_ms as i64);
    lib.finish_meeting(&m.id, ended_at, duration_ms)?;
    if m.status == MeetingStatus::Recording {
        lib.set_status(&m.id, MeetingStatus::Recovered)?;
    }
    // The pipeline writes the file when it finishes, which it never did.
    let written = lib.segments(&m.id).and_then(|s| if s.is_empty() { Ok(()) } else { lib.write_transcript_json(&m.id) });
    if let Err(e) = written {
        eprintln!("tmee: recovered meeting {}: cannot write transcript.json: {e}", m.id);
    }
    Ok(())
}
