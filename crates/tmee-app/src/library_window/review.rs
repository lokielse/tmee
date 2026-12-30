//! Local, opt-in second pass on finalized recordings. All offsets are on the media timeline.
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use tmee_ai::Cancel;
use tmee_model::live::{Segment, SegmentId, Speaker};
use tmee_model::{AudioPreset, MeetingId, TrackKind};
use tmee_store::{Library, Voiceprint};

use super::review_models::{CANCELLED, VOICE_LIBRARY, VOICE_MODEL, Whisper, run as run_program, run_heard};

use crate::l10n::{Language, tr, tr_with, translate};

/// What a speaker is called until somebody names them.
const SPEAKER: &str = t!("Speaker {number}");

/// What speaker `number` of a meeting is called until somebody names them, in the app's language.
pub fn default_speaker_name(number: i64) -> String {
    tr_with(SPEAKER, &[("number", &number)])
}

/// `SPEAKER` in every language Tmee speaks: a transcript keeps the name in the language its
/// speakers were told apart in.
pub(super) fn default_speaker_names() -> Vec<&'static str> {
    Language::ALL.iter().map(|language| translate(*language, SPEAKER).unwrap_or(SPEAKER)).collect()
}

type Row<'a> = (i64, i64, &'a str);

/// Whoever waits for a review: what stops it, and who is told how far it is.
#[derive(Clone, Copy)]
pub(crate) struct Watch<'a> {
    pub cancel: &'a Cancel,
    /// Gets how many percent of it are done, now and then and in order; never all of them.
    pub percent: &'a (dyn Fn(u8) + Sync),
}

/// How much of a track's audio, `seconds` long, a program has dealt with when it prints `line`:
/// from 0 to 1. The recognizer prints the sentences as it gets to them (`12.340 -- 15.600: …`);
/// the other one says how far it is (`progress 43.10%`), and prints its result at the end.
fn done(line: &str, seconds: f64, whisper: bool) -> Option<f64> {
    let share = if whisper {
        line.split_once(" -- ")?.1.split_once(": ")?.0.parse::<f64>().ok()? / seconds
    } else {
        line.strip_prefix("progress ")?.strip_suffix('%')?.trim().parse::<f64>().ok()? / 100.0
    };
    share.is_finite().then(|| share.clamp(0.0, 1.0))
}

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

/// What Whisper calls the meeting's language. It knows Cantonese as Chinese.
fn whisper_language(language: &str) -> String {
    let code = language.split(['-', '_']).next().unwrap_or("en").to_ascii_lowercase();
    if code == "yue" { "zh".into() } else { code }
}

/// What the speech recognizer is started with for this model and the meeting's language.
fn whisper_args(model: Whisper, language: &str) -> Vec<String> {
    let [encoder, decoder, tokens] = model.files();
    vec![
        "--silero-vad-model=silero_vad.onnx".into(),
        format!("--whisper-encoder={encoder}"),
        format!("--whisper-decoder={decoder}"),
        format!("--tokens={tokens}"),
        "--num-threads=4".into(),
        format!("--whisper-language={}", whisper_language(language)),
    ]
}

/// What a failed program is said to have failed with: what it complains about helps nobody, and
/// that it was cancelled is no failure.
fn failed(text: &str, cancel: &Cancel) -> String {
    if cancel.is_cancelled() { CANCELLED.to_owned() } else { text.to_owned() }
}

/// Writes the track's audio to `wav` as the models read it: 16 kHz, one channel, 16 bits.
fn decode(file: &Path, wav: &Path, cancel: &Cancel) -> Result<(), String> {
    let mut convert = Command::new("/usr/bin/afconvert");
    convert.arg(file).arg(wav).args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"]);
    run_program(&mut convert, cancel, || {})
        .and_then(|_| plain_header(wav).map_err(|e| e.to_string()))
        .map_err(|_| failed(tr("Could not decode this audio track."), cancel))
}

/// Describes the 16-bit samples in `wav` the way every program can read.
///
/// For a file with a channel layout, as every `.m4a` with one channel has, `afconvert` writes the
/// extensible form of the description, which is 40 bytes long, and the speech programs refuse
/// anything but the plain one of 16. The plain one is the beginning of the other, so it is made
/// from it in place, and what is left becomes a chunk that readers skip.
fn plain_header(wav: &Path) -> std::io::Result<()> {
    use std::io::{Error, Read as _, Seek as _, SeekFrom, Write as _};
    const PCM: [u8; 2] = [1, 0];
    const EXTENSIBLE: [u8; 2] = [0xfe, 0xff];
    let mut file = std::fs::File::options().read(true).write(true).open(wav)?;
    let mut riff = [0; 12];
    file.read_exact(&mut riff)?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
        return Err(Error::other("not a WAVE file"));
    }
    loop {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        if &chunk[..4] != b"fmt " {
            // Chunks begin at even places.
            file.seek(SeekFrom::Current(i64::from(size) + i64::from(size % 2)))?;
            continue;
        }
        let mut tag = [0; 2];
        file.read_exact(&mut tag)?;
        if tag == EXTENSIBLE && size == 40 {
            file.seek(SeekFrom::Current(-6))?;
            file.write_all(&16u32.to_le_bytes())?;
            file.write_all(&PCM)?;
            file.seek(SeekFrom::Current(14))?;
            file.write_all(b"JUNK")?;
            file.write_all(&16u32.to_le_bytes())?;
        }
        return Ok(());
    }
}

/// What the model says about one track's audio: the speech as `whisper` hears it, else who speaks
/// when. Cancelling ends the program that is running. `heard` gets how much of the track is done,
/// from 0 to 1.
///
/// With `helper` (Tmee itself, see `crate::recognize`) that hears the speech, and its first words
/// are not cut off; without it the program that came with the models does.
fn infer(root: &Path, wav: &Path, whisper: Option<Whisper>, language: &str, helper: Option<&Path>, cancel: &Cancel, heard: &(dyn Fn(f64) + Sync)) -> Result<String, String> {
    // As `decode` writes it: 16,000 samples a second, each of two bytes.
    let seconds = std::fs::metadata(wav).map_or(0.0, |m| m.len() as f64 / 32_000.0);
    let bin = root.join("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/bin");
    let mut cmd = if let (Some(model), Some(helper)) = (whisper, helper) {
        let mut cmd = Command::new(helper);
        cmd.args(["recognize", VOICE_LIBRARY, "silero_vad.onnx"]).args(model.files()).arg(whisper_language(language));
        cmd
    } else if let Some(model) = whisper {
        let mut cmd = Command::new(bin.join("sherpa-onnx-vad-with-offline-asr"));
        cmd.args(whisper_args(model, language));
        cmd
    } else {
        let mut cmd = Command::new(bin.join("sherpa-onnx-offline-speaker-diarization"));
        cmd.args(["--clustering.cluster-threshold=0.70", "--segmentation.pyannote-model=sherpa-onnx-pyannote-segmentation-3-0/model.onnx"]);
        cmd.arg(format!("--embedding.model={VOICE_MODEL}"));
        // As many as the recognizer has. With one, which is what it takes by itself, an hour of
        // speech is listened to for more than twenty minutes; what it finds is the same.
        cmd.args(["--segmentation.num-threads=4", "--embedding.num-threads=4"]);
        cmd
    };
    let line = |line: &str| done(line, seconds, whisper.is_some()).into_iter().for_each(heard);
    run_heard(cmd.current_dir(root).arg(wav), cancel, || {}, &line).map_err(|_| failed(tr("Local processing failed. Check the recording and language."), cancel))
}

/// How much of a speaker's speech a voiceprint is made of at most,
const VOICE_MS: i64 = 60_000;
/// how little of it is enough to tell a voice from,
const VOICE_MIN_MS: i64 = 4_000;
/// and how short a stretch of it is not worth listening to.
const VOICE_PIECE_MS: i64 = 500;

/// Where in a track `label` is heard best: the longest stretches in which nobody else speaks, up
/// to `VOICE_MS` of them, in the order they were said. `None`: too little to tell a voice from.
fn voice_ranges(turns: &[Row<'_>], label: &str) -> Option<Vec<(i64, i64)>> {
    let mut pieces = Vec::new();
    for &(start, end, _) in turns.iter().filter(|t| t.2 == label) {
        // What is left of the turn once the others' turns are cut out of it.
        let mut left = vec![(start, end)];
        for &(a, b, _) in turns.iter().filter(|t| t.2 != label) {
            left = left.into_iter().flat_map(|(s, e)| [(s, e.min(a)), (s.max(b), e)]).filter(|(s, e)| e > s).collect();
        }
        pieces.extend(left.into_iter().filter(|(s, e)| e - s >= VOICE_PIECE_MS));
    }
    pieces.sort_by_key(|&(s, e)| (s - e, s));
    let mut total = 0;
    pieces.retain_mut(|(s, e)| {
        *e = (*e).min(*s + VOICE_MS - total);
        total += (*e - *s).max(0);
        e > s
    });
    pieces.sort();
    (total >= VOICE_MIN_MS).then_some(pieces)
}

/// The embeddings that `Tmee voiceprints` printed, by speaker and of length 1. A line that is
/// not one is left out.
fn parse_voices(output: &str) -> HashMap<&str, Vec<f32>> {
    output
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let label = words.next()?;
            let embedding = words.map(|w| w.parse::<f32>().ok()).collect::<Option<Vec<_>>>()?;
            // Of a number that is none (`inf`, `NaN`) the length is none either.
            let length = embedding.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>().sqrt();
            (length > 0.0 && length.is_finite()).then(|| (label, embedding.iter().map(|v| (f64::from(*v) / length) as f32).collect()))
        })
        .collect()
}

/// What each speaker of `turns` sounds like in the track's audio, as far as it can be told.
/// `helper` is Tmee itself (`crate::voiceprints`).
fn voices<'a>(helper: &Path, root: &Path, wav: &Path, turns: &[Row<'a>], labels: impl Iterator<Item = &'a str>, cancel: &Cancel) -> Result<HashMap<String, Vec<f32>>, String> {
    let mut labels: Vec<&str> = labels.collect();
    labels.sort_unstable();
    let speakers: Vec<String> = labels
        .into_iter()
        .filter_map(|label| {
            let ranges = voice_ranges(turns, label)?;
            Some(format!("{label}={}", ranges.iter().map(|(s, e)| format!("{s}-{e}")).collect::<Vec<_>>().join(",")))
        })
        .collect();
    if speakers.is_empty() {
        return Ok(HashMap::new());
    }
    let mut cmd = Command::new(helper);
    cmd.arg("voiceprints").arg(root.join(VOICE_LIBRARY)).arg(root.join(VOICE_MODEL)).arg(wav).args(speakers);
    let output = run_program(&mut cmd, cancel, || {})?;
    Ok(parse_voices(&output).into_iter().map(|(label, e)| (label.to_owned(), e)).collect())
}

/// Names the speakers of the meeting's transcript, or with `whisper` writes the transcript again
/// from its audio with that model. Nothing is changed before all of it is done, so cancelling
/// leaves the transcript as it was.
///
/// With `helper` (Tmee itself, see `crate::voiceprints`) the speakers that are told apart are
/// also listened to, and what they sound like is kept with them. Without it, or when that fails,
/// they are told apart all the same.
///
/// Returns what to tell the user when only a part of it could be done.
pub(super) fn run(lib: &Library, id: &MeetingId, root: &Path, model: Option<Whisper>, locale: &str, helper: Option<&Path>, watch: Watch<'_>) -> Result<Option<String>, String> {
    let cancel = watch.cancel;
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
    let mut failure = None;
    let mut prints = Vec::new();
    let mut tracks = lib.tracks(id).map_err(|e| e.to_string())?;
    tracks.retain(|t| t.kind != TrackKind::Screen && (whisper || t.kind == target));
    let of = tracks.len() as f64;
    for (nth, track) in tracks.into_iter().enumerate() {
        let kind = track.kind;
        // The tracks are as long as the meeting, each of them. What is saved is not done before.
        let heard = |share: f64| (watch.percent)(((nth as f64 + share) / of * 100.0).min(99.0) as u8);
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let wav = tmp.path().join("audio.wav");
        let output = match decode(&lib.meeting_dir(id).join(track.file_name), &wav, cancel).and_then(|()| infer(root, &wav, model, locale, helper, cancel, &heard)) {
            Ok(out) => out,
            Err(e) if whisper && !cancel.is_cancelled() => {
                failure = Some((kind, e));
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
            let mut clusters = HashMap::new();
            for line in after.iter_mut().filter(|s| s.track == kind) {
                if let Some(label) = best(&rows, line.start_ms, line.end_ms) {
                    let next = clusters.len() as i64 + 1;
                    let cluster = *clusters.entry(label).or_insert(next);
                    line.speaker = Some(Speaker {
                        cluster,
                        name: default_speaker_name(cluster),
                    });
                    changed = true;
                } else {
                    line.speaker = None;
                }
            }
            if let Some(helper) = helper {
                // In the audio file, which starts `start_offset_ms` into the meeting.
                let turns: Vec<Row<'_>> = rows.iter().map(|&(start, end, label)| (start - track.start_offset_ms, end - track.start_offset_ms, label)).collect();
                match voices(helper, root, &wav, &turns, clusters.keys().copied(), cancel) {
                    Ok(heard) => prints.extend(clusters.iter().filter_map(|(label, &cluster)| {
                        Some(Voiceprint { cluster, name: None, model: VOICE_MODEL.into(), embedding: heard.get(*label)?.clone() })
                    })),
                    Err(_) if cancel.is_cancelled() => return Err(CANCELLED.into()),
                    // The speakers are told apart; only nobody will be recognised by this meeting.
                    Err(e) => eprintln!("tmee: meeting {id}: no voiceprints: {e}"),
                }
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    if !changed {
        return Err(failure.map_or_else(|| tr("No matching speech found. The transcript was kept.").into(), |(_, e)| e));
    }
    if whisper && meeting.language.is_none() {
        lib.set_meeting_languages(id, locale, meeting.translate_to.as_deref())
            .map_err(|e| e.to_string())?;
    }
    after.sort_by_key(|s| s.start_ms);
    if whisper {
        // The microphone's file has what it heard of the speakers.
        after = tmee_core::live::echo::without_echoes(after);
        lib.save_review(id, &before, &after).map_err(|e| e.to_string())?;
        return Ok(failure.map(|(kind, _)| {
            let kept = if kind == TrackKind::Mic {
                tr("Your microphone's audio could not be refined. Its part of the transcript was kept as it was.")
            } else {
                tr("The other participants' audio could not be refined. Its part of the transcript was kept as it was.")
            };
            kept.into()
        }));
    }
    lib.save_speakers(id, &before, &after, &prints).map_err(|e| e.to_string())?;
    Ok(None)
}
#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    use tmee_store::{NewMeeting, TrackRecord};

    use super::*;

    fn run(lib: &Library, id: &MeetingId, root: &Path, model: Option<Whisper>, locale: &str, helper: Option<&Path>, cancel: &Cancel) -> Result<Option<String>, String> {
        super::run(lib, id, root, model, locale, helper, Watch { cancel, percent: &|_| {} })
    }

    #[test]
    fn a_review_says_how_far_it_is() {
        assert_eq!(done("15.000 -- 30.000: at 3 -- 4: words", 120.0, true), Some(0.25));
        assert_eq!(done("119.000 -- 121.000: the end", 120.0, true), Some(1.0));
        assert_eq!(done("1.000 -- 2.000: words", 0.0, true), None);
        assert_eq!(done("progress 43.10%", 120.0, false), Some(0.431));
        for other in ["Started", "progress", "progress x%", "Duration : 600.000 s", ""] {
            assert_eq!((done(other, 120.0, true), done(other, 120.0, false)), (None, None), "{other}");
        }

        let tmp = tempfile::tempdir().unwrap();
        let (lib, id, root) = recorded(tmp.path());
        let told = |model| {
            let told = std::sync::Mutex::new(Vec::new());
            super::run(&lib, &id, &root, model, "en-US", None, Watch { cancel: &Cancel::default(), percent: &|p| told.lock().unwrap().push(p) }).unwrap();
            told.into_inner().unwrap()
        };
        let bin = root.join("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/bin");
        program(&bin.join("sherpa-onnx-offline-speaker-diarization"), "progress 0.50%\nprogress 50.00%\nprogress 100.00%\n0.000 -- 4.500 speaker_01", 0);
        assert_eq!(told(None), [0, 50, 99]);
        // Both of the tracks, one after the other; each is twenty seconds long.
        program(&bin.join("sherpa-onnx-vad-with-offline-asr"), "1.000 -- 5.000: One\n6.000 -- 15.000: two", 0);
        std::fs::copy(lib.meeting_dir(&id).join("system.wav"), lib.meeting_dir(&id).join("mic.wav")).unwrap();
        lib.add_track(&id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.wav".into(), start_offset_ms: 0, sample_rate: 16_000, channels: 1 }).unwrap();
        assert_eq!(told(Some(Whisper::Small)), [12, 37, 62, 87]);
    }

    #[test]
    fn a_speaker_nobody_named_has_a_name_in_every_language() {
        assert_eq!(default_speaker_names(), ["Speaker {number}", "说话人 {number}"]);
    }

    /// A second of a tone as `Tmee` keeps a track with `channels`: AAC in an `.m4a`.
    fn kept_track(dir: &Path, channels: u16) -> PathBuf {
        let (plain, track) = (dir.join("tone.wav"), dir.join(format!("{channels}.m4a")));
        let samples: Vec<u8> = (0..48_000).flat_map(|i| (((i as f32 * 0.06).sin() * 9_000.0) as i16).to_le_bytes().repeat(channels.into())).collect();
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(channels.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());
        wav.extend((96_000 * u32::from(channels)).to_le_bytes());
        wav.extend((2 * channels).to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        std::fs::write(&plain, wav).unwrap();
        assert!(Command::new("/usr/bin/afconvert").arg(&plain).arg(&track).args(["-f", "m4af", "-d", "aac"]).status().unwrap().success());
        track
    }

    /// The speech programs read a description of 16 bytes right after the file's own, and then
    /// look for the samples.
    #[test]
    fn the_microphone_and_the_systems_sound_are_decoded_for_the_speech_programs() {
        let dir = tempfile::tempdir().unwrap();
        for channels in [1, 2] {
            let wav = dir.path().join("audio.wav");
            decode(&kept_track(dir.path(), channels), &wav, &Cancel::default()).unwrap();
            let bytes = std::fs::read(&wav).unwrap();
            let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            assert_eq!((&bytes[12..16], number(16)), (&b"fmt "[..], 16), "{channels} channels");
            assert_eq!(bytes[20..24], [1, 0, 1, 0], "PCM, one channel");
            assert_eq!((number(24), bytes[34]), (16_000, 16));
            let mut at = 36;
            while &bytes[at..at + 4] != b"data" {
                at += 8 + number(at + 4) as usize;
            }
            let samples = number(at + 4) as usize;
            assert_eq!(at + 8 + samples, bytes.len(), "the chunks end where the file does");
            assert!((31_000..34_000).contains(&samples), "about a second: {samples}");
            assert!(bytes[at + 8..].as_chunks().0.iter().any(|s| i16::from_le_bytes(*s) > 5_000), "it is heard");
        }
    }

    #[test]
    fn a_voice_is_heard_where_nobody_else_speaks() {
        let turns = [(0, 10_000, "a"), (4_000, 6_000, "b"), (12_000, 12_400, "a"), (20_000, 23_000, "a"), (30_000, 31_000, "b")];
        // The middle of the first turn is the other speaker's as well, and 0.4 s say nothing.
        assert_eq!(voice_ranges(&turns, "a"), Some(vec![(0, 4_000), (6_000, 10_000), (20_000, 23_000)]));
        assert_eq!(voice_ranges(&turns, "b"), None, "one second is too little");
        assert_eq!(voice_ranges(&turns, "c"), None);
        assert_eq!(voice_ranges(&[(0, 3_999, "a")], "a"), None);
        assert_eq!(voice_ranges(&[(0, 4_000, "a")], "a"), Some(vec![(0, 4_000)]));
        // Half a second is the shortest stretch that is listened to.
        assert_eq!(voice_ranges(&[(0, 3_500, "a"), (3_500, 5_000, "b"), (5_000, 5_500, "a")], "a"), Some(vec![(0, 3_500), (5_000, 5_500)]));
        assert_eq!(voice_ranges(&[(0, 4_000, "a"), (4_000, 5_000, "b"), (5_000, 5_499, "a")], "a"), Some(vec![(0, 4_000)]));
    }

    #[test]
    fn a_voice_is_made_of_the_longest_stretches_up_to_a_minute() {
        let turns = [(0, 20_000, "a"), (30_000, 80_000, "a"), (100_000, 105_000, "a"), (200_000, 230_000, "a")];
        // Fifty seconds, then ten of the thirty; the shorter ones are not needed.
        assert_eq!(voice_ranges(&turns, "a"), Some(vec![(30_000, 80_000), (200_000, 210_000)]));
    }

    #[test]
    fn what_the_helper_prints_is_read_by_speaker_at_length_one() {
        let heard = parse_voices("speaker_00 3 4\nnoise\nspeaker_01 0 0\nspeaker_02 1 x\nspeaker_03 NaN 1\n\nspeaker_04 -2e0 0 0\nspeaker_05 inf 1\nspeaker_06 1e39 1\n");
        let mut speakers: Vec<_> = heard.iter().map(|(label, e)| (*label, e.clone())).collect();
        speakers.sort_by_key(|(label, _)| *label);
        assert_eq!(speakers, [("speaker_00", vec![0.6, 0.8]), ("speaker_04", vec![-1.0, 0.0, 0.0])]);
    }

    /// A program that prints `output`, having written what it was started with to `<path>.args`.
    fn program(path: &Path, output: &str, exit: i32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}.args'\ncat <<'END'\n{output}\nEND\nexit {exit}\n", path.display());
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn started_with(path: &Path) -> Vec<String> {
        std::fs::read_to_string(format!("{}.args", path.display())).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// A meeting with twenty seconds of silence on its system track, which starts a second in,
    /// and three lines; `root` has a program that hears two speakers take turns in it.
    fn recorded(dir: &Path) -> (Library, MeetingId, PathBuf) {
        let lib = Library::open(&dir.join("db"), &dir.join("Library")).unwrap();
        let id = lib.create_meeting(NewMeeting { folder: lib.inbox(), title: "Sync".into(), started_at: 0, audio_preset: AudioPreset::SystemAndMic, video: None }).unwrap().id;
        let samples = 20 * 16_000u32;
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend([16_000u32.to_le_bytes(), 32_000u32.to_le_bytes()].concat());
        wav.extend([2u16.to_le_bytes(), 16u16.to_le_bytes()].concat());
        wav.extend(b"data");
        wav.extend((samples * 2).to_le_bytes());
        wav.resize(wav.len() + samples as usize * 2, 0);
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(lib.meeting_dir(&id).join("system.wav"), wav).unwrap();
        lib.add_track(&id, TrackRecord { kind: TrackKind::System, file_name: "system.wav".into(), start_offset_ms: 1000, sample_rate: 16_000, channels: 1 }).unwrap();
        lib.set_status(&id, tmee_model::MeetingStatus::Ready).unwrap();
        for (start_ms, end_ms) in [(1_000, 5_000), (6_000, 11_000), (12_000, 17_000)] {
            let line = Segment { speaker: None, id: SegmentId::new(), meeting: id.clone(), track: TrackKind::System, start_ms, end_ms, text: "words".into(), translation: None };
            lib.add_segment(&line).unwrap();
        }
        let root = dir.join("models");
        program(
            &root.join("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/bin/sherpa-onnx-offline-speaker-diarization"),
            "Started\n0.000 -- 4.500 speaker_01\n5.000 -- 10.000 speaker_00\n11.000 -- 16.000 speaker_01",
            0,
        );
        (lib, id, root)
    }

    fn speakers(lib: &Library, id: &MeetingId) -> Vec<String> {
        lib.segments(id).unwrap().into_iter().map(|s| s.speaker.map_or_else(String::new, |s| format!("{} {}", s.cluster, s.name))).collect()
    }

    #[test]
    fn a_track_that_cannot_be_refined_is_kept_and_told_about() {
        let tmp = tempfile::tempdir().unwrap();
        let (lib, id, root) = recorded(tmp.path());
        let line = Segment { speaker: None, id: SegmentId::new(), meeting: id.clone(), track: TrackKind::Mic, start_ms: 20_000, end_ms: 21_000, text: "my own words".into(), translation: None };
        lib.add_segment(&line).unwrap();
        let refine = || run(&lib, &id, &root, Some(Whisper::Small), "en-US", None, &Cancel::default());
        program(&root.join("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/bin/sherpa-onnx-vad-with-offline-asr"), "0.500 -- 4.000: Better words", 0);
        assert_eq!(refine(), Ok(None));
        // Its file is gone.
        lib.add_track(&id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.m4a".into(), start_offset_ms: 0, sample_rate: 48_000, channels: 1 }).unwrap();
        assert_eq!(refine(), Ok(Some("Your microphone's audio could not be refined. Its part of the transcript was kept as it was.".into())));
        let texts: Vec<_> = lib.segments(&id).unwrap().into_iter().map(|s| s.text).collect();
        assert_eq!(texts, ["Better words", "my own words"]);
        // Nothing could be refined.
        std::fs::remove_file(lib.meeting_dir(&id).join("system.wav")).unwrap();
        assert_eq!(refine(), Err("Could not decode this audio track.".into()));
    }

    #[test]
    fn tmee_itself_hears_the_speech_when_it_can() {
        let tmp = tempfile::tempdir().unwrap();
        let (lib, id, root) = recorded(tmp.path());
        let helper = tmp.path().join("Tmee");
        program(&helper, "0.500 -- 4.000: We decided", 0);
        run(&lib, &id, &root, Some(Whisper::Turbo), "yue-CN", Some(&helper), &Cancel::default()).unwrap();
        let args = started_with(&helper);
        assert_eq!(args[..7], [
            "recognize",
            VOICE_LIBRARY,
            "silero_vad.onnx",
            "sherpa-onnx-whisper-turbo/turbo-encoder.int8.onnx",
            "sherpa-onnx-whisper-turbo/turbo-decoder.int8.onnx",
            "sherpa-onnx-whisper-turbo/turbo-tokens.txt",
            "zh",
        ]);
        assert!(args[7].ends_with("/audio.wav") && args.len() == 8, "{args:?}");
        assert_eq!(lib.segments(&id).unwrap().iter().map(|s| (s.start_ms, s.text.as_str())).collect::<Vec<_>>(), [(1_500, "We decided")]);
    }

    #[test]
    fn the_speakers_that_are_told_apart_are_listened_to() {
        let tmp = tempfile::tempdir().unwrap();
        let (lib, id, root) = recorded(tmp.path());
        let helper = tmp.path().join("Tmee");
        program(&helper, "speaker_00 3 4\nspeaker_01 0 2", 0);
        run(&lib, &id, &root, None, "en-US", Some(&helper), &Cancel::default()).unwrap();
        assert_eq!(speakers(&lib, &id), ["1 Speaker 1", "2 Speaker 2", "1 Speaker 1"], "numbered as they first speak");
        let prints = lib.voiceprints(&id).unwrap();
        assert_eq!(prints.iter().map(|p| (p.cluster, p.name.clone(), p.model.as_str(), p.embedding.clone())).collect::<Vec<_>>(), [
            (1, None, "wespeaker_en_voxceleb_resnet34_LM.onnx", vec![0.0, 1.0]),
            (2, None, "wespeaker_en_voxceleb_resnet34_LM.onnx", vec![0.6, 0.8]),
        ]);

        // Tmee was started to listen to the file that the speakers were told apart in, where
        // each of them speaks alone, at the times in that file.
        let args = started_with(&helper);
        assert_eq!(args[0], "voiceprints");
        assert_eq!(args[1..3], [root.join(VOICE_LIBRARY).display().to_string(), root.join(VOICE_MODEL).display().to_string()]);
        assert!(args[3].ends_with("/audio.wav"), "{args:?}");
        assert_eq!(args[4..], ["speaker_00=5000-10000", "speaker_01=0-4500,11000-16000"]);
        let diarization = started_with(&root.join("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/bin/sherpa-onnx-offline-speaker-diarization"));
        assert_eq!(diarization.last(), Some(&args[3]));
        assert!(diarization.contains(&"--embedding.model=wespeaker_en_voxceleb_resnet34_LM.onnx".to_owned()), "{diarization:?}");
        assert!(diarization.contains(&"--segmentation.num-threads=4".to_owned()) && diarization.contains(&"--embedding.num-threads=4".to_owned()), "{diarization:?}");
    }

    #[test]
    fn speakers_are_told_apart_also_when_they_cannot_be_listened_to() {
        let tmp = tempfile::tempdir().unwrap();
        let (lib, id, root) = recorded(tmp.path());
        // Nothing to listen with.
        run(&lib, &id, &root, None, "en-US", None, &Cancel::default()).unwrap();
        assert_eq!(speakers(&lib, &id), ["1 Speaker 1", "2 Speaker 2", "1 Speaker 1"]);
        assert!(lib.voiceprints(&id).unwrap().is_empty());

        // Listening fails, and then hears only one of them.
        let helper = tmp.path().join("Tmee");
        program(&helper, "speaker_00 3 4", 1);
        run(&lib, &id, &root, None, "en-US", Some(&helper), &Cancel::default()).unwrap();
        assert!(lib.voiceprints(&id).unwrap().is_empty());
        program(&helper, "speaker_00 3 4", 0);
        run(&lib, &id, &root, None, "en-US", Some(&helper), &Cancel::default()).unwrap();
        assert_eq!(lib.voiceprints(&id).unwrap().iter().map(|p| p.cluster).collect::<Vec<_>>(), [2]);
        assert_eq!(speakers(&lib, &id), ["1 Speaker 1", "2 Speaker 2", "1 Speaker 1"]);

        // Stopped while it listens: the transcript stays as it was.
        lib.rename_speaker(&id, 2, "Priya").unwrap();
        let cancel = Cancel::default();
        std::fs::write(&helper, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let stop = cancel.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            stop.cancel();
        });
        assert_eq!(run(&lib, &id, &root, None, "en-US", Some(&helper), &cancel), Err(CANCELLED.to_owned()));
        stopper.join().unwrap();
        assert_eq!(speakers(&lib, &id), ["1 Speaker 1", "2 Priya", "1 Speaker 1"]);
        assert_eq!(lib.voiceprints(&id).unwrap().iter().map(|p| p.name.clone()).collect::<Vec<_>>(), [Some("Priya".to_owned())]);
    }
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

/// Two system voices take turns in two meetings; whoever was named in the first is recognised in
/// the second. Run the test program itself, so that only it gets the other home:
///
/// ```text
/// cargo build -p tmee-app && cargo test -p tmee-app --lib --no-run
/// HOME=<an empty folder> TMEE_APP=target/debug/tmee-app <the test program> --ignored voices_are_recognised
/// ```
#[test]
#[ignore = "downloads ~64 MB from GitHub (run with an isolated HOME), speaks with /usr/bin/say, and needs the built app in TMEE_APP"]
fn voices_are_recognised_in_a_later_meeting() {
    use tmee_store::{NewMeeting, TrackRecord};
    let helper = std::path::PathBuf::from(std::env::var_os("TMEE_APP").expect("TMEE_APP: where the built tmee-app is"));
    let cancel = Cancel::default();
    let root = super::review_models::prepare(None, true, &cancel, &mut |_| {}).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let lib = Library::open(&tmp.path().join("db"), &tmp.path().join("Library")).unwrap();
    // 16 kHz, one channel, 16 bits: what `voice` says, without the file's head.
    let say = |voice: &str, text: &str| -> Vec<u8> {
        let (aiff, wav) = (tmp.path().join("say.aiff"), tmp.path().join("say.wav"));
        assert!(Command::new("/usr/bin/say").args(["-v", voice, "-o"]).arg(&aiff).arg(text).status().unwrap().success(), "no voice {voice}");
        decode(&aiff, &wav, &cancel).unwrap();
        let file = std::fs::read(&wav).unwrap();
        let data = file.windows(4).position(|w| w == b"data").unwrap() + 8;
        file[data..].to_vec()
    };
    let meeting = |started_at: i64, turns: &[(&str, &str)]| -> MeetingId {
        let id = lib.create_meeting(NewMeeting { folder: lib.inbox(), title: "Sync".into(), started_at, audio_preset: AudioPreset::SystemAndMic, video: None }).unwrap().id;
        let mut pcm = Vec::new();
        for (voice, text) in turns {
            let start_ms = pcm.len() as i64 / 32;
            pcm.extend(say(voice, text));
            let line = Segment { speaker: None, id: SegmentId::new(), meeting: id.clone(), track: TrackKind::System, start_ms, end_ms: pcm.len() as i64 / 32, text: (*text).into(), translation: None };
            lib.add_segment(&line).unwrap();
            // Half a second before the next one starts.
            pcm.resize(pcm.len() + 16_000, 0);
        }
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend([16_000u32.to_le_bytes(), 32_000u32.to_le_bytes()].concat());
        wav.extend([2u16.to_le_bytes(), 16u16.to_le_bytes()].concat());
        wav.extend(b"data");
        wav.extend((pcm.len() as u32).to_le_bytes());
        wav.extend(pcm);
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(lib.meeting_dir(&id).join("system.wav"), wav).unwrap();
        lib.add_track(&id, TrackRecord { kind: TrackKind::System, file_name: "system.wav".into(), start_offset_ms: 0, sample_rate: 16_000, channels: 1 }).unwrap();
        lib.set_status(&id, tmee_model::MeetingStatus::Ready).unwrap();
        run(&lib, &id, &root, None, "en-US", Some(&helper), Watch { cancel: &cancel, percent: &|_| {} }).unwrap();
        id
    };
    let clusters = |id: &MeetingId| -> Vec<i64> { lib.segments(id).unwrap().into_iter().map(|s| s.speaker.expect("a speaker").cluster).collect() };

    let first = meeting(1000, &[
        ("Daniel", "Morning everyone, let us go through the release. Two items are still open, the migration script and the change log."),
        ("Samantha", "I looked at the numbers from last week and the conversion rate went up slightly. We should keep the experiment running."),
        ("Daniel", "Because of that I do not think Friday works any more. Let us move the release to Monday and tell the others today."),
    ]);
    let heard = clusters(&first);
    assert!(heard[0] == heard[2] && heard[0] != heard[1], "{heard:?}");
    assert_eq!(lib.voiceprints(&first).unwrap().len(), 2);
    assert!(tmee_core::voices::suggested_names(&lib, &first).unwrap().is_empty(), "nobody has a name yet");
    lib.rename_speaker(&first, heard[0], "Daniel").unwrap();
    lib.rename_speaker(&first, heard[1], "Samantha").unwrap();

    let second = meeting(2000, &[
        ("Samantha", "Can somebody share the screen please? I would like to walk through the design for the new onboarding flow first."),
        ("Daniel", "Sure, give me a second. The staging server was restarted this morning, so the first page may take a while to load."),
        ("Samantha", "Thank you. While we wait, the budget for the next quarter was approved yesterday, with two small changes."),
    ]);
    let heard = clusters(&second);
    assert!(heard[0] == heard[2] && heard[0] != heard[1], "{heard:?}");
    let suggested = tmee_core::voices::suggested_names(&lib, &second).unwrap();
    assert_eq!(suggested.get(&heard[0]).map(String::as_str), Some("Samantha"), "{suggested:?}");
    assert_eq!(suggested.get(&heard[1]).map(String::as_str), Some("Daniel"), "{suggested:?}");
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
    run(&lib, &id, &root, Some(Whisper::Small), "en-US", None, Watch { cancel: &Cancel::default(), percent: &|_| {} }).unwrap();
    assert_eq!(lib.segments(&id).unwrap().len(), 4);
    assert_eq!(lib.meeting(&id).unwrap().language.as_deref(), Some("en-US"));
    assert!(lib.search("Monday").unwrap()[0].start_ms >= 1200);
    run(&lib, &id, &root, None, "en-US", None, Watch { cancel: &Cancel::default(), percent: &|_| {} }).unwrap();
    lib.rename_speaker(&id, 1, "Alice").unwrap();
    let lines = lib.segments(&id).unwrap();
    assert_eq!(
        lines.iter().map(|s| s.speaker.as_ref().unwrap().name.as_str()).collect::<Vec<_>>(),
        ["Alice", "Speaker 2", "Alice", "Speaker 2"]
    );
    run(&lib, &id, &root, Some(Whisper::Small), "en-US", None, Watch { cancel: &Cancel::default(), percent: &|_| {} }).unwrap();
    lib.restore_previous(&id).unwrap();
    assert_eq!(lib.segments(&id).unwrap(), lines);
    lib.rename_speaker(&id, 2, "Alice").unwrap();
    run(&lib, &id, &root, Some(Whisper::Small), "en-US", None, Watch { cancel: &Cancel::default(), percent: &|_| {} }).unwrap();
    assert_eq!(lib.segments(&id).unwrap()[1].speaker.as_ref().unwrap().cluster, 2);
}
