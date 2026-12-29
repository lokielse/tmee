//! Local, opt-in second pass on finalized recordings. All offsets are on the media timeline.
use std::path::Path;
use std::process::Command;
use tmee_ai::Cancel;
use tmee_model::live::{Segment, SegmentId, Speaker};
use tmee_model::{AudioPreset, MeetingId, TrackKind};
use tmee_store::Library;

use super::review_models::{CANCELLED, Whisper, run as run_program};

use crate::l10n::tr;

type Row<'a> = (i64, i64, &'a str);

fn parse(output: &str, offset: i64, whisper: bool) -> Result<Vec<Row<'_>>, String> {
    let timestamp = |s: &str| {
        s.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 1000.0).round() as i64 + offset)
            .ok_or(tr("Invalid model timestamp"))
    };
    let mut rows = Vec::new();
    for line in output.lines() {
        let Some((start, tail)) = line.split_once(" -- ") else { continue };
        let (end, text) = tail.split_once(if whisper { ": " } else { " " }).ok_or(tr("Unexpected model output"))?;
        let (start, end) = (timestamp(start)?, timestamp(end)?);
        if end <= start {
            return Err(tr("Invalid model interval").into());
        }
        if !text.trim().is_empty() {
            rows.push((start, end, text.trim()));
        }
    }
    Ok(rows)
}

fn best<T: Copy>(rows: &[(i64, i64, T)], start: i64, end: i64) -> Option<T> {
    rows.iter()
        .filter_map(|&(a, b, label)| {
            let overlap = end.min(b) - start.max(a);
            (overlap > 0).then_some((overlap, label))
        })
        .max_by_key(|p| p.0)
        .map(|p| p.1)
}

/// What the speech recognizer is started with for this model and the meeting's language.
fn whisper_args(model: Whisper, language: &str) -> Vec<String> {
    let [encoder, decoder, tokens] = model.files();
    let code = language.split(['-', '_']).next().unwrap_or("en").to_ascii_lowercase();
    vec![
        "--silero-vad-model=silero_vad.onnx".into(),
        format!("--whisper-encoder={encoder}"),
        format!("--whisper-decoder={decoder}"),
        format!("--tokens={tokens}"),
        "--num-threads=4".into(),
        // Whisper knows Cantonese as Chinese.
        format!("--whisper-language={}", if code == "yue" { "zh" } else { &code }),
    ]
}

/// What the model says about one track: the speech as `whisper` hears it, else who speaks when.
/// Cancelling ends the program that is running.
fn infer(root: &Path, file: &Path, whisper: Option<Whisper>, language: &str, cancel: &Cancel) -> Result<String, String> {
    // What a program complains about helps nobody; that it was cancelled is no failure.
    let failed = |text: &str| if cancel.is_cancelled() { CANCELLED.to_owned() } else { text.to_owned() };
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let wav = tmp.path().join("audio.wav");
    let mut convert = Command::new("/usr/bin/afconvert");
    convert.arg(file).arg(&wav).args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"]);
    run_program(&mut convert, cancel, || {}).map_err(|_| failed(tr("Could not decode this audio track.")))?;
    let bin = root.join("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/bin");
    let mut cmd = if let Some(model) = whisper {
        let mut cmd = Command::new(bin.join("sherpa-onnx-vad-with-offline-asr"));
        cmd.args(whisper_args(model, language));
        cmd
    } else {
        let mut cmd = Command::new(bin.join("sherpa-onnx-offline-speaker-diarization"));
        cmd.args([
            "--clustering.cluster-threshold=0.70",
            "--segmentation.pyannote-model=sherpa-onnx-pyannote-segmentation-3-0/model.onnx",
            "--embedding.model=wespeaker_en_voxceleb_resnet34_LM.onnx",
        ]);
        cmd
    };
    run_program(cmd.current_dir(root).arg(wav), cancel, || {}).map_err(|_| failed(tr("Local processing failed. Check the recording and language.")))
}

/// Names the speakers of the meeting's transcript, or with `whisper` writes the transcript again
/// from its audio with that model. Nothing is changed before all of it is done, so cancelling
/// leaves the transcript as it was.
pub(super) fn run(lib: &Library, id: &MeetingId, root: &Path, model: Option<Whisper>, locale: &str, cancel: &Cancel) -> Result<(), String> {
    let whisper = model.is_some();
    let meeting = lib.meeting(id).map_err(|e| e.to_string())?;
    let before = lib.segments(id).map_err(|e| e.to_string())?;
    let mut after = before.clone();
    let target = if meeting.audio_preset == AudioPreset::MicOnly {
        TrackKind::Mic
    } else {
        TrackKind::System
    };
    let mut changed = false;
    let mut failed = None;
    for track in lib.tracks(id).map_err(|e| e.to_string())? {
        let kind = track.kind;
        if kind == TrackKind::Screen || (!whisper && kind != target) {
            continue;
        }
        let output = match infer(root, &lib.meeting_dir(id).join(track.file_name), model, locale, cancel) {
            Ok(out) => out,
            Err(e) if whisper && !cancel.is_cancelled() => {
                failed = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let rows = parse(&output, track.start_offset_ms, whisper)?;
        if rows.is_empty() {
            continue;
        }
        if whisper {
            let names: Vec<_> = before
                .iter()
                .filter(|s| s.track == kind)
                .filter_map(|s| s.speaker.as_ref().map(|sp| (s.start_ms, s.end_ms, sp)))
                .collect();
            after.retain(|s| s.track != kind);
            for (start_ms, end_ms, text) in rows {
                let speaker = best(&names, start_ms, end_ms).cloned();
                after.push(Segment {
                    id: SegmentId::new(),
                    meeting: id.clone(),
                    track: kind,
                    start_ms,
                    end_ms,
                    text: text.into(),
                    translation: None,
                    speaker,
                });
            }
            changed = true;
        } else {
            let mut clusters = std::collections::HashMap::new();
            for line in after.iter_mut().filter(|s| s.track == kind) {
                if let Some(label) = best(&rows, line.start_ms, line.end_ms) {
                    let next = clusters.len() as i64 + 1;
                    let cluster = *clusters.entry(label).or_insert(next);
                    line.speaker = Some(Speaker {
                        cluster,
                        name: trf!("Speaker {number}", number = cluster),
                    });
                    changed = true;
                } else {
                    line.speaker = None;
                }
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    if !changed {
        return Err(failed.unwrap_or_else(|| tr("No matching speech found. The transcript was kept.").into()));
    }
    if whisper && meeting.language.is_none() {
        lib.set_meeting_languages(id, locale, meeting.translate_to.as_deref())
            .map_err(|e| e.to_string())?;
    }
    after.sort_by_key(|s| s.start_ms);
    if whisper {
        // The microphone's file has what it heard of the speakers.
        after = tmee_core::live::echo::without_echoes(after);
    }
    lib.save_review(id, &before, &after).map_err(|e| e.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlap_uses_track_offset_and_keeps_the_same_cluster_after_a_gap() {
        let turns = parse(
            "Started\n0.010 -- 1.000 speaker_09\n1.000 -- 2.000 speaker_04\n2.400 -- 3.000 speaker_09",
            700,
            false,
        )
        .unwrap();
        assert_eq!(best(&turns, 0, 600), None);
        assert_eq!(best(&turns, 1400, 2500), Some("speaker_04"));
        assert_eq!(best(&turns, 3150, 3600), Some("speaker_09"));
    }
    #[test]
    fn whisper_runs_the_chosen_model_in_the_language_of_the_meeting() {
        let small = whisper_args(Whisper::Small, "en-US");
        assert!(small.contains(&"--whisper-encoder=sherpa-onnx-whisper-small/small-encoder.int8.onnx".to_owned()), "{small:?}");
        assert!(small.contains(&"--whisper-language=en".to_owned()), "{small:?}");
        let turbo = whisper_args(Whisper::Turbo, "zh_CN");
        for expected in [
            "--whisper-encoder=sherpa-onnx-whisper-turbo/turbo-encoder.int8.onnx",
            "--whisper-decoder=sherpa-onnx-whisper-turbo/turbo-decoder.int8.onnx",
            "--tokens=sherpa-onnx-whisper-turbo/turbo-tokens.txt",
            "--whisper-language=zh",
        ] {
            assert!(turbo.contains(&expected.to_owned()), "{expected} is missing in {turbo:?}");
        }
        // Whisper knows Cantonese as Chinese.
        assert!(whisper_args(Whisper::Turbo, "yue-CN").contains(&"--whisper-language=zh".to_owned()));
    }

    #[test]
    fn whisper_keeps_punctuation_and_rejects_bad_timestamps() {
        let rows = parse("0.500 -- 1.234: Plan: ship -- Friday", 200, true).unwrap();
        assert_eq!(rows, vec![(700, 1434, "Plan: ship -- Friday")]);
        assert!(parse("0.500 -- NaN: invalid", 0, true).is_err());
    }
}

#[test]
#[ignore = "requires downloaded review models and a two-voice ABAB WAV fixture"]
fn local_review_round_trip() {
    use tmee_store::{NewMeeting, TrackRecord};
    let root = std::path::PathBuf::from(std::env::var_os("TMEE_REVIEW_FIXTURES").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let lib = Library::open(&tmp.path().join("db"), tmp.path()).unwrap();
    let id = lib
        .create_meeting(NewMeeting {
            folder: lib.inbox(),
            title: "Test".into(),
            started_at: 0,
            audio_preset: AudioPreset::SystemAndMic,
            video: None,
        })
        .unwrap()
        .id;
    std::fs::copy(root.join("demo.wav"), lib.meeting_dir(&id).join("system.wav")).unwrap();
    lib.add_track(
        &id,
        TrackRecord {
            kind: TrackKind::System,
            file_name: "system.wav".into(),
            start_offset_ms: 1200,
            sample_rate: 16000,
            channels: 1,
        },
    )
    .unwrap();
    lib.set_status(&id, tmee_model::MeetingStatus::Ready).unwrap();
    run(&lib, &id, &root, Some(Whisper::Small), "en-US", &Cancel::default()).unwrap();
    assert_eq!(lib.segments(&id).unwrap().len(), 4);
    assert_eq!(lib.meeting(&id).unwrap().language.as_deref(), Some("en-US"));
    assert!(lib.search("Monday").unwrap()[0].start_ms >= 1200);
    run(&lib, &id, &root, None, "en-US", &Cancel::default()).unwrap();
    lib.rename_speaker(&id, 1, "Alice").unwrap();
    let lines = lib.segments(&id).unwrap();
    assert_eq!(
        lines.iter().map(|s| s.speaker.as_ref().unwrap().name.as_str()).collect::<Vec<_>>(),
        ["Alice", "Speaker 2", "Alice", "Speaker 2"]
    );
    run(&lib, &id, &root, Some(Whisper::Small), "en-US", &Cancel::default()).unwrap();
    lib.restore_previous(&id).unwrap();
    assert_eq!(lib.segments(&id).unwrap(), lines);
    lib.rename_speaker(&id, 2, "Alice").unwrap();
    run(&lib, &id, &root, Some(Whisper::Small), "en-US", &Cancel::default()).unwrap();
    assert_eq!(lib.segments(&id).unwrap()[1].speaker.as_ref().unwrap().cluster, 2);
}
