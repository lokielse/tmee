mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::{CopyEncoder, FailEncoder, ShortEncoder};
use tmee_capture::caf::{CafWriter, read_caf, read_caf_info};
use tmee_capture::writer::TrackWriter;
use tmee_core::finalize::{Encoder, Finalizer, recover_interrupted, scan_interrupted, scan_interrupted_except};
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AudioFrame, AudioPreset, MeetingId, MeetingStatus, TrackKind, VideoTargetKind};
use tmee_store::{Library, NewMeeting, TrackRecord};

fn lib() -> (tempfile::TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn meeting(l: &Library, video: Option<VideoTargetKind>) -> MeetingId {
    l.create_meeting(NewMeeting { folder: l.inbox(), title: "t".into(), started_at: 1_000, audio_preset: AudioPreset::SystemAndMic, video })
        .unwrap()
        .id
}

fn sine(secs: f64, channels: u16, hz: f32) -> Vec<f32> {
    let frames = (secs * 48_000.0) as usize;
    let mut v = Vec::with_capacity(frames * channels as usize);
    for i in 0..frames {
        let s = (2.0 * std::f32::consts::PI * hz * i as f32 / 48_000.0).sin() * 0.5;
        for _ in 0..channels {
            v.push(s);
        }
    }
    v
}

fn write_caf(path: &Path, secs: f64, channels: u16) {
    let mut w = CafWriter::create(path, 48_000, channels).unwrap();
    w.write_f32(&sine(secs, channels, 440.0)).unwrap();
    w.finish().unwrap();
}

/// A finished recording: CAFs on disk and registered, status `Finalizing`.
fn finished_meeting(l: &Library) -> MeetingId {
    let id = meeting(l, None);
    let dir = l.meeting_dir(&id);
    write_caf(&dir.join("system.caf"), 1.0, 2);
    write_caf(&dir.join("mic.caf"), 1.0, 1);
    l.add_track(&id, TrackRecord { kind: TrackKind::System, file_name: "system.caf".into(), start_offset_ms: 0, sample_rate: 48_000, channels: 2 }).unwrap();
    l.add_track(&id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.caf".into(), start_offset_ms: 12, sample_rate: 48_000, channels: 1 }).unwrap();
    l.finish_meeting(&id, 2_000, 1_000).unwrap();
    l.set_status(&id, MeetingStatus::Finalizing).unwrap();
    id
}

fn file_of(l: &Library, id: &MeetingId, kind: TrackKind) -> String {
    l.tracks(id).unwrap().into_iter().find(|t| t.kind == kind).unwrap().file_name
}

#[test]
fn finalize_replaces_caf_with_m4a() {
    let (_d, l) = lib();
    let id = finished_meeting(&l);
    let dir = l.meeting_dir(&id);
    Finalizer::new(l.clone(), Arc::new(CopyEncoder)).finalize(&id).unwrap();

    assert_eq!(file_of(&l, &id, TrackKind::System), "system.m4a");
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.m4a");
    assert!(dir.join("system.m4a").exists() && dir.join("mic.m4a").exists());
    assert!(!dir.join("system.caf").exists() && !dir.join("mic.caf").exists(), "CAFs must be deleted");
    // Everything but the file name is untouched.
    let mic = l.tracks(&id).unwrap().into_iter().find(|t| t.kind == TrackKind::Mic).unwrap();
    assert_eq!((mic.start_offset_ms, mic.sample_rate, mic.channels), (12, 48_000, 1));
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
}

#[test]
fn encoder_failure_keeps_caf_playable() {
    let (_d, l) = lib();
    let id = finished_meeting(&l);
    let dir = l.meeting_dir(&id);
    Finalizer::new(l.clone(), Arc::new(FailEncoder)).finalize(&id).unwrap();

    assert_eq!(file_of(&l, &id, TrackKind::System), "system.caf");
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.caf");
    assert_eq!(read_caf(&dir.join("system.caf")).unwrap().samples.len(), 96_000);
    assert!(!dir.join("system.m4a").exists() && !dir.join("mic.m4a").exists(), "partial output must be removed");
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
}

#[test]
fn duration_mismatch_counts_as_encoder_failure() {
    let (_d, l) = lib();
    let id = meeting(&l, None);
    let dir = l.meeting_dir(&id);
    write_caf(&dir.join("mic.caf"), 2.0, 1);
    l.add_track(&id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.caf".into(), start_offset_ms: 0, sample_rate: 48_000, channels: 1 }).unwrap();
    Finalizer::new(l.clone(), Arc::new(ShortEncoder)).finalize(&id).unwrap();

    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.caf");
    assert!(dir.join("mic.caf").exists());
    assert!(!dir.join("mic.m4a").exists(), "a too-short m4a must be deleted");
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
}

#[test]
fn recover_interrupted_marks_recovered() {
    let (_d, l) = lib();
    let id = meeting(&l, None);
    let path = l.meeting_dir(&id).join("system.caf");
    let (tx, rx) = crossbeam_channel::unbounded();
    let w = TrackWriter::start(&path, 48_000, 2, rx).unwrap();
    let samples: Arc<[f32]> = sine(2.0, 2, 440.0).into();
    tx.send(AudioFrame { track: TrackKind::System, host_time_ns: 0, sample_rate: 48_000, channels: 2, samples }).unwrap();
    // Let the writer flush (every 1 s), then "crash": the size is never patched.
    std::thread::sleep(Duration::from_millis(1_500));
    std::mem::forget(w);
    std::mem::forget(tx);
    assert!(l.tracks(&id).unwrap().is_empty());

    // A finished meeting must not be touched.
    let done = finished_meeting(&l);
    l.set_status(&done, MeetingStatus::Ready).unwrap();

    let recovered = recover_interrupted(&l, &Finalizer::new(l.clone(), Arc::new(CopyEncoder))).unwrap();
    assert_eq!(recovered.recovered, vec![id.clone()]);
    assert!(recovered.unfinished.is_empty());

    let m = l.meeting(&id).unwrap();
    assert_eq!(m.status, MeetingStatus::Recovered);
    let dur = m.duration_ms.unwrap();
    assert!((1_980..=2_020).contains(&dur), "duration {dur}");
    assert!(m.ended_at.is_some());
    let t = l.tracks(&id).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].kind, t[0].file_name.as_str(), t[0].start_offset_ms, t[0].sample_rate, t[0].channels), (TrackKind::System, "system.m4a", 0, 48_000, 2));
    assert!(!path.exists());
    assert_eq!(l.meeting(&done).unwrap().status, MeetingStatus::Ready);
    assert_eq!(file_of(&l, &done, TrackKind::System), "system.caf");
}

#[test]
fn recovery_keeps_registered_offsets_and_handles_video() {
    let (_d, l) = lib();
    // Crashed while finalizing; mic registered at its first frame with a real offset.
    let id = meeting(&l, Some(VideoTargetKind::Display));
    let dir = l.meeting_dir(&id);
    write_caf(&dir.join("mic.caf"), 1.5, 1);
    l.add_track(&id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.caf".into(), start_offset_ms: 40, sample_rate: 48_000, channels: 1 }).unwrap();
    std::fs::write(dir.join("screen.mp4"), b"not playable").unwrap();
    l.set_status(&id, MeetingStatus::Finalizing).unwrap();

    let recovered = recover_interrupted(&l, &Finalizer::new(l.clone(), Arc::new(FailEncoder))).unwrap();
    assert_eq!(recovered.unfinished, vec![id.clone()]);
    let m = l.meeting(&id).unwrap();
    assert_eq!(m.status, MeetingStatus::Ready, "stopped cleanly: finished, not Recovered");
    assert!((1_490..=1_510).contains(&m.duration_ms.unwrap()));
    assert!(!m.has_video, "an unplayable screen.mp4 clears the video flag");
    assert!(dir.join("screen.mp4").exists(), "recovery never deletes user data");
    let t = l.tracks(&id).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].file_name.as_str(), t[0].start_offset_ms), ("mic.caf", 40));
}

/// Reports a playable duration for any file (stands in for a valid screen.mp4).
struct PlayableEncoder;
impl Encoder for PlayableEncoder {
    fn encode(&self, src: &Path, dst: &Path, _channels: u16) -> tmee_core::Result<()> {
        std::fs::copy(src, dst)?;
        Ok(())
    }
    fn duration_ms(&self, path: &Path) -> Option<u64> {
        read_caf_info(path).ok().map(|i| i.duration_ms()).or(Some(1_234))
    }
}

#[test]
fn recovery_registers_playable_video() {
    let (_d, l) = lib();
    let id = meeting(&l, Some(VideoTargetKind::Window));
    let dir = l.meeting_dir(&id);
    write_caf(&dir.join("mic.caf"), 1.0, 1);
    std::fs::write(dir.join("screen.mp4"), b"movie").unwrap();
    recover_interrupted(&l, &Finalizer::new(l.clone(), Arc::new(PlayableEncoder))).unwrap();
    let m = l.meeting(&id).unwrap();
    assert!(m.has_video);
    let t = l.tracks(&id).unwrap();
    let screen = t.iter().find(|t| t.kind == TrackKind::Screen).expect("screen track");
    assert_eq!((screen.file_name.as_str(), screen.start_offset_ms, screen.sample_rate, screen.channels), ("screen.mp4", 0, 0, 0));
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.m4a");
}

#[cfg(target_os = "macos")]
#[test]
fn aac_encode_real_file_duration_matches() {
    use tmee_capture::macos::media_duration_ms;
    use tmee_core::finalize::AacEncoder;

    let d = tempfile::tempdir().unwrap();
    // A finished stereo file.
    let src = d.path().join("system.caf");
    write_caf(&src, 3.0, 2);
    let dst = d.path().join("system.m4a");
    AacEncoder.encode(&src, &dst, 2).unwrap();
    let ms = media_duration_ms(&dst).expect("m4a readable");
    assert!((2_970..=3_030).contains(&ms), "stereo duration {ms}");
    assert_eq!(AacEncoder.duration_ms(&dst), Some(ms));

    // A crashed mono file (data size still -1).
    let src = d.path().join("mic.caf");
    let mut w = CafWriter::create(&src, 48_000, 1).unwrap();
    w.write_f32(&sine(3.0, 1, 300.0)).unwrap();
    w.flush().unwrap();
    std::mem::forget(w);
    let dst = d.path().join("mic.m4a");
    AacEncoder.encode(&src, &dst, 1).unwrap();
    let ms = media_duration_ms(&dst).expect("m4a readable");
    assert!((2_970..=3_030).contains(&ms), "mono duration {ms}");
    // Compressed: 64 kbps AAC is ~24 KB for 3 s (plus ~60 KB of header padding) vs 288 KB of PCM.
    assert!(std::fs::metadata(&dst).unwrap().len() < std::fs::metadata(&src).unwrap().len() / 2);

    // A missing source fails cleanly and leaves no output.
    let bad = d.path().join("bad.m4a");
    assert!(AacEncoder.encode(&d.path().join("missing.caf"), &bad, 1).is_err());
    assert!(!bad.exists());
}

/// Interrupted after the store said `.m4a` but before the CAF was deleted.
fn m4a_recorded_with_leftover_caf(l: &Library, m4a: &[u8]) -> MeetingId {
    let id = meeting(l, None);
    let dir = l.meeting_dir(&id);
    write_caf(&dir.join("mic.caf"), 1.0, 1);
    std::fs::write(dir.join("mic.m4a"), m4a).unwrap();
    l.add_track(&id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.m4a".into(), start_offset_ms: 0, sample_rate: 48_000, channels: 1 }).unwrap();
    l.set_status(&id, MeetingStatus::Finalizing).unwrap();
    id
}

#[test]
fn leftover_caf_is_removed_only_when_the_m4a_is_good() {
    let (_d, l) = lib();
    // Good m4a (CopyEncoder's "m4a" is a CAF copy, so its duration matches).
    let good = m4a_recorded_with_leftover_caf(&l, b"");
    let dir = l.meeting_dir(&good);
    std::fs::copy(dir.join("mic.caf"), dir.join("mic.m4a")).unwrap();
    Finalizer::new(l.clone(), Arc::new(CopyEncoder)).finalize(&good).unwrap();
    assert_eq!(file_of(&l, &good, TrackKind::Mic), "mic.m4a");
    assert!(dir.join("mic.m4a").exists());
    assert!(!dir.join("mic.caf").exists());

    // Truncated m4a (power loss before it reached the disk): the CAF is the only good copy.
    let bad = m4a_recorded_with_leftover_caf(&l, b"trunc");
    let dir = l.meeting_dir(&bad);
    Finalizer::new(l.clone(), Arc::new(FailEncoder)).finalize(&bad).unwrap();
    assert_eq!(file_of(&l, &bad, TrackKind::Mic), "mic.caf", "record reverted to the CAF");
    assert_eq!(read_caf(&dir.join("mic.caf")).unwrap().samples.len(), 48_000);
    assert!(!dir.join("mic.m4a").exists(), "bad m4a deleted");

    // With a working encoder the reverted track is encoded again.
    let again = m4a_recorded_with_leftover_caf(&l, b"trunc");
    let dir = l.meeting_dir(&again);
    Finalizer::new(l.clone(), Arc::new(CopyEncoder)).finalize(&again).unwrap();
    assert_eq!(file_of(&l, &again, TrackKind::Mic), "mic.m4a");
    assert_eq!(read_caf_info(&dir.join("mic.m4a")).unwrap().frames, 48_000);
    assert!(!dir.join("mic.caf").exists());
}

#[test]
fn partial_m4a_with_caf_record_is_reencoded() {
    let (_d, l) = lib();
    let id = finished_meeting(&l);
    let dir = l.meeting_dir(&id);
    std::fs::write(dir.join("mic.m4a"), b"partial").unwrap();
    Finalizer::new(l.clone(), Arc::new(CopyEncoder)).finalize(&id).unwrap();
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.m4a");
    assert_eq!(read_caf_info(&dir.join("mic.m4a")).unwrap().frames, 48_000);
    assert!(!dir.join("mic.caf").exists());
}

#[test]
fn recover_interrupted_is_idempotent() {
    let (_d, l) = lib();
    let id = meeting(&l, None);
    write_caf(&l.meeting_dir(&id).join("mic.caf"), 1.0, 1);
    let f = Finalizer::new(l.clone(), Arc::new(FailEncoder));
    assert_eq!(recover_interrupted(&l, &f).unwrap().recovered, vec![id.clone()]);
    let (m1, t1) = (l.meeting(&id).unwrap(), l.tracks(&id).unwrap());
    let again = recover_interrupted(&l, &f).unwrap();
    assert!(again.recovered.is_empty() && again.unfinished.is_empty());
    assert_eq!((l.meeting(&id).unwrap(), l.tracks(&id).unwrap()), (m1, t1));
}

#[test]
fn recovery_keeps_duration_of_a_finished_meeting() {
    let (_d, l) = lib();
    let id = finished_meeting(&l); // duration_ms 1000 recorded at stop, CAFs are 1 s
    l.finish_meeting(&id, 2_000, 1_050).unwrap();
    recover_interrupted(&l, &Finalizer::new(l.clone(), Arc::new(FailEncoder))).unwrap();
    let m = l.meeting(&id).unwrap();
    assert_eq!((m.status, m.duration_ms, m.ended_at), (MeetingStatus::Ready, Some(1_050), Some(2_000)));
}

#[test]
fn scan_marks_recovered_without_encoding_and_finish_encodes() {
    let (_d, l) = lib();
    let id = meeting(&l, None);
    let dir = l.meeting_dir(&id);
    write_caf(&dir.join("mic.caf"), 1.0, 1);
    let f = Finalizer::new(l.clone(), Arc::new(CopyEncoder));

    // Phase 1: everything a new recording must not race with; no encoding yet.
    let r = scan_interrupted(&l, &f).unwrap();
    assert_eq!(r.recovered, vec![id.clone()]);
    let m = l.meeting(&id).unwrap();
    assert_eq!(m.status, MeetingStatus::Recovered);
    assert!((990..=1_010).contains(&m.duration_ms.unwrap()));
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.caf");
    assert!(!dir.join("mic.m4a").exists(), "not encoded in phase 1");

    // A recording started in between is not touched by phase 2.
    let new = meeting(&l, None);
    // Phase 2.
    r.finish(&f);
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.m4a");
    assert!(!dir.join("mic.caf").exists());
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Recovered);
    assert_eq!(l.meeting(&new).unwrap().status, MeetingStatus::Recording);
}

#[test]
fn a_meeting_whose_files_are_out_of_reach_is_left_for_a_launch_that_finds_them() {
    let (_d, l) = lib();
    // Interrupted while recording, and stopped but not encoded: both on a disk that is away.
    let away = meeting(&l, Some(VideoTargetKind::Display));
    let stopped = finished_meeting(&l);
    let here = meeting(&l, None);
    write_caf(&l.meeting_dir(&here).join("mic.caf"), 1.0, 1);
    let f = Finalizer::new(l.clone(), Arc::new(CopyEncoder));

    let r = scan_interrupted_except(&l, &f, &|id| *id == away || *id == stopped).unwrap();
    assert_eq!((r.recovered.as_slice(), r.unfinished.as_slice()), ([here.clone()].as_slice(), [].as_slice()));
    r.finish(&f);
    let m = l.meeting(&away).unwrap();
    assert_eq!((m.status, m.duration_ms, m.ended_at, m.has_video), (MeetingStatus::Recording, None, None, true), "nothing is written down about it");
    assert_eq!(l.meeting(&stopped).unwrap().status, MeetingStatus::Finalizing);
    assert_eq!(file_of(&l, &stopped, TrackKind::Mic), "mic.caf", "and nothing of it is encoded");
    assert_eq!(l.meeting(&here).unwrap().status, MeetingStatus::Recovered);

    // The launch that finds the files recovers both.
    write_caf(&l.meeting_dir(&away).join("mic.caf"), 2.0, 1);
    let r = scan_interrupted(&l, &f).unwrap();
    assert_eq!((r.recovered.as_slice(), r.unfinished.as_slice()), ([away.clone()].as_slice(), [stopped.clone()].as_slice()));
    let m = l.meeting(&away).unwrap();
    assert_eq!(m.status, MeetingStatus::Recovered);
    assert!((1_990..=2_010).contains(&m.duration_ms.unwrap()), "{:?}", m.duration_ms);
}

#[test]
fn finalizing_meeting_is_finished_to_ready_not_recovered() {
    let (_d, l) = lib();
    let id = finished_meeting(&l); // stopped cleanly, app quit before encoding
    let f = Finalizer::new(l.clone(), Arc::new(CopyEncoder));
    let r = scan_interrupted(&l, &f).unwrap();
    assert!(r.recovered.is_empty());
    assert_eq!(r.unfinished, vec![id.clone()]);
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Finalizing, "phase 1 leaves it for phase 2");
    r.finish(&f);
    let m = l.meeting(&id).unwrap();
    assert_eq!((m.status, m.duration_ms), (MeetingStatus::Ready, Some(1_000)));
    assert_eq!(file_of(&l, &id, TrackKind::Mic), "mic.m4a");
    assert_eq!(file_of(&l, &id, TrackKind::System), "system.m4a");
}

#[test]
fn recovery_writes_the_transcript_of_a_crashed_meeting() {
    let (_d, l) = lib();
    let (crashed, quiet, broken) = (meeting(&l, None), meeting(&l, None), meeting(&l, None));
    for id in [&crashed, &broken] {
        l.add_segment(&Segment {
            speaker: None,
            id: SegmentId::new(),
            meeting: id.clone(),
            track: TrackKind::Mic,
            start_ms: 0,
            end_ms: 500,
            text: "last words".into(),
            translation: None,
        })
        .unwrap();
    }
    // Writing fails: a directory is in the way. The meeting is recovered all the same.
    std::fs::create_dir(l.meeting_dir(&broken).join("transcript.json")).unwrap();
    std::fs::write(l.meeting_dir(&broken).join("transcript.json/x"), b"").unwrap();

    let r = scan_interrupted(&l, &Finalizer::new(l.clone(), Arc::new(CopyEncoder))).unwrap();
    assert_eq!(r.recovered.len(), 3);
    let json = std::fs::read_to_string(l.meeting_dir(&crashed).join("transcript.json")).unwrap();
    assert!(json.contains("last words"));
    assert!(!l.meeting_dir(&quiet).join("transcript.json").exists(), "nothing was heard");
    assert_eq!(l.meeting(&broken).unwrap().status, MeetingStatus::Recovered);
}
