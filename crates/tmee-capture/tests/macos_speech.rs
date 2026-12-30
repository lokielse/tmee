//! On-device speech (SpeechAnalyzer/SpeechTranscriber) tests. The ignored ones need the en-US
//! speech assets installed: `cargo test -p tmee-capture --test macos_speech -- --include-ignored`
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Command;

use tmee_capture::macos::speech::{AppleSpeech, LangStatus, speech_locales};
use tmee_model::live::{SttEngine, SttUpdate};

const SENTENCE: &str = "We moved the release to Monday because the API is not ready.";
/// Two sentences 2 s apart, so file transcription yields at least two finals.
const TWO_SENTENCES: &str = "We moved the release to Monday because the API is not ready. [[slnc 2000]] Alice will update the page tomorrow.";

/// Speaks `SENTENCE` into a 48 kHz mono float32 WAV in `dir`.
fn fixture(dir: &Path) -> PathBuf {
    speak(dir, SENTENCE)
}

/// Speaks `text` into a 48 kHz mono float32 WAV in `dir`.
fn speak(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join("s.wav");
    let status = Command::new("say")
        .arg("-o")
        .arg(&path)
        .args(["--file-format=WAVE", "--data-format=LEF32@48000", text])
        .status()
        .expect("run say");
    assert!(status.success(), "say failed");
    path
}

/// The fixture's samples and duration in seconds.
fn read_wav(path: &Path) -> (Vec<f32>, f64) {
    let mut r = hound::WavReader::open(path).expect("open wav");
    let spec = r.spec();
    assert_eq!((spec.sample_rate, spec.channels), (48_000, 1));
    let samples: Vec<f32> = r.samples::<f32>().map(|s| s.expect("sample")).collect();
    let dur = samples.len() as f64 / 48_000.0;
    (samples, dur)
}

/// Streams `samples` through a new en-US stream in 480-frame chunks; returns every update.
fn stream_samples(samples: &[f32]) -> Vec<SttUpdate> {
    let engine = AppleSpeech;
    let mut stream = engine.start("en-US", 48_000, 1).expect("start");
    let rx = stream.updates();
    for chunk in samples.chunks(480) {
        stream.push(chunk);
    }
    stream.finish().expect("finish");
    rx.try_iter().collect()
}

fn joined_finals(updates: &[SttUpdate]) -> String {
    updates.iter().filter(|u| u.is_final).map(|u| u.text.as_str()).collect::<Vec<_>>().join(" ")
}

#[test]
fn locales_include_en_us() {
    let locales = speech_locales();
    let en = locales.iter().find(|l| l.id == "en-US").unwrap_or_else(|| panic!("no en-US in {locales:?}"));
    assert!(!en.name.is_empty());
    assert!(matches!(en.status, LangStatus::Installed | LangStatus::Downloadable));
}

#[test]
#[ignore = "needs en-US speech assets"]
fn streams_fixture_in_10ms_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let (samples, dur) = read_wav(&fixture(dir.path()));
    AppleSpeech.prepare("en-US", &mut |_| {}).expect("prepare");

    let updates = stream_samples(&samples);
    let first_final = updates.iter().position(|u| u.is_final).expect("no final");
    assert!(updates[..first_final].iter().any(|u| !u.is_final), "no volatile before the first final: {updates:?}");
    let text = joined_finals(&updates);
    assert!(text.contains("release") && text.contains("Monday"), "finals: {text:?}");
    let last = updates.iter().rev().find(|u| u.is_final).unwrap();
    assert!(last.end_s <= dur + 0.5, "last final ends at {} but the file lasts {dur}", last.end_s);
}

/// Audio waits while the analyzer is behind, as when it loads its model: the first words of a
/// recording are not lost.
#[test]
#[ignore = "needs en-US speech assets"]
fn the_first_words_wait_for_the_analyzer() {
    let dir = tempfile::tempdir().unwrap();
    let (mut samples, _) = read_wav(&fixture(dir.path()));
    samples.extend(std::iter::repeat_n(0.0, 20 * 48_000));
    let text = joined_finals(&stream_samples(&samples));
    assert!(text.contains("release") && text.contains("Monday"), "finals: {text:?}");
}

/// A minute of audio pushed at once overflows the stream's queue; what follows keeps its time.
#[test]
#[ignore = "needs en-US speech assets"]
fn dropped_audio_does_not_shift_later_times() {
    const SILENCE_S: usize = 60;
    let dir = tempfile::tempdir().unwrap();
    let (samples, dur) = read_wav(&fixture(dir.path()));
    let mut stream = AppleSpeech.start("en-US", 48_000, 1).expect("start");
    let rx = stream.updates();
    let silence = [0.0; 480];
    for _ in 0..SILENCE_S * 100 {
        stream.push(&silence);
    }
    std::thread::sleep(std::time::Duration::from_secs(3));
    for chunk in samples.chunks(480) {
        stream.push(chunk);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    stream.finish().expect("finish");
    let finals: Vec<_> = rx.try_iter().filter(|u| u.is_final && !u.text.trim().is_empty()).collect();
    assert!(joined_finals(&finals).contains("Monday"), "finals: {finals:?}");
    let (first, last) = (finals.first().unwrap(), finals.last().unwrap());
    let start = SILENCE_S as f64;
    assert!(first.start_s >= start - 0.5, "speech starts at {start} s, reported at {}", first.start_s);
    assert!(last.end_s <= start + dur + 0.5 && last.end_s >= start + dur - 1.5, "speech ends at {}, reported at {}", start + dur, last.end_s);
}

#[test]
#[ignore = "needs en-US speech assets"]
fn two_streams_run_concurrently() {
    let dir = tempfile::tempdir().unwrap();
    let (samples, _) = read_wav(&fixture(dir.path()));
    let results: Vec<String> = std::thread::scope(|s| {
        let a = s.spawn(|| joined_finals(&stream_samples(&samples)));
        let b = s.spawn(|| joined_finals(&stream_samples(&samples)));
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    for text in results {
        assert!(text.contains("Monday"), "finals: {text:?}");
    }
}

#[test]
#[ignore = "needs en-US speech assets"]
fn transcribes_file() {
    let dir = tempfile::tempdir().unwrap();
    let wav = speak(dir.path(), TWO_SENTENCES);
    let finals = AppleSpeech.transcribe_file(&wav, "en-US").expect("transcribe");
    assert!(finals.len() >= 2, "expected at least two finals: {finals:?}");
    assert!(finals.iter().all(|u| u.is_final));
    assert!(finals.windows(2).all(|w| w[0].start_s < w[1].start_s), "starts not increasing: {finals:?}");
    assert!(joined_finals(&finals).contains("Monday"));
}

#[test]
fn unknown_locale_is_unsupported() {
    let err = AppleSpeech.start("xx-XX", 48_000, 1).err().expect("xx-XX must fail");
    assert!(err.contains("xx-XX"), "error does not name the locale: {err}");
    assert!(err.contains("does not support"), "error does not say the locale is unsupported: {err}");
}

/// `localeToRelease` is not exported, so its source file is compiled together with these checks.
#[test]
fn a_reserved_locale_is_released_only_when_needed_and_unused() {
    const CHECKS: &str = r#"
func check(_ got: String?, _ want: String?, _ what: String) {
    if got != want { fatalError("\(what): got \(got ?? "nil"), want \(want ?? "nil")") }
}
check(localeToRelease(for: "c", reserved: ["a"], inUse: [], limit: 2), nil, "room left")
check(localeToRelease(for: "b", reserved: ["a", "b"], inUse: [], limit: 2), nil, "already reserved")
check(localeToRelease(for: "c", reserved: ["a", "b"], inUse: ["a", "c"], limit: 2), "b", "skips the one in use")
check(localeToRelease(for: "c", reserved: ["a", "b"], inUse: ["a", "b", "c"], limit: 2), nil, "all in use")
let used = LocalesInUse()
used.begin("a"); used.begin("a"); used.begin("b"); used.end("a"); used.end("b")
if used.ids != ["a"] { fatalError("in use: \(used.ids)") }
used.end("a")
if !used.ids.isEmpty { fatalError("in use: \(used.ids)") }
"#;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../macos/TmeeKit/Sources/TmeeKit/SpeechLocales.swift");
    let dir = tempfile::tempdir().unwrap();
    let (main, bin) = (dir.path().join("main.swift"), dir.path().join("checks"));
    std::fs::write(&main, CHECKS).unwrap();
    let built = Command::new("xcrun").args(["swiftc", "-o"]).arg(&bin).arg(&source).arg(&main).output().expect("run swiftc");
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = Command::new(&bin).output().expect("run the checks");
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
}
