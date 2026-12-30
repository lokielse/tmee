//! `Tmee recognize …`: what is said in a recording, sentence by sentence.
//!
//! The app runs itself with this to refine a transcript, in a process of its own as
//! `voiceprints` is. It does what sherpa-onnx's `sherpa-onnx-vad-with-offline-asr` does with the
//! same models and settings, and prints the same lines, except for one thing: the detector finds
//! the start of speech a little late, and a first word that starts softly was cut off. Each
//! stretch of speech is therefore listened to from `LEAD` before its start.
//!
//! ```text
//! Tmee recognize <libsherpa-onnx-c-api.dylib> <vad.onnx> <encoder.onnx> <decoder.onnx> <tokens.txt> <language> <audio.wav>
//! ```
//!
//! `audio.wav` is 16-bit PCM with one channel and 16,000 samples a second. For each stretch a
//! line is printed as soon as it is known: `<start> -- <end>: <text>`, in seconds. `start` is
//! where the detector found it.

use std::ffi::{CStr, CString, c_char, c_void};
use std::fs::File;
use std::io::{Read, Seek, Write as _};
use std::path::Path;

use crate::voiceprints::{Library, Wav};

const RATE: u32 = 16_000;
/// How much is listened to before the start of speech, in samples: 300 ms.
const LEAD: u64 = 4_800;
/// What the detector looks at at a time.
const WINDOW: usize = 512;
/// Shorter stretches are no speech.
const SHORTEST: u64 = 1_600;

/// The part of a recording to listen to for the speech from `start` to `end`: from a little
/// before it, but not from before `heard`, where the speech before it ended.
fn with_lead(start: u64, end: u64, heard: u64) -> (u64, u64) {
    (start.saturating_sub(LEAD).max(heard).min(start), end)
}

/// `SherpaOnnxVadModelConfig` of sherpa-onnx's `c-api.h`, with the detector for Silero's model.
/// The other one there is all zero: not used.
#[repr(C)]
struct VadConfig {
    model: *const c_char,
    threshold: f32,
    min_silence: f32,
    min_speech: f32,
    window: i32,
    max_speech: f32,
    /// The detector's part is a struct of its own there, and ends where a pointer could start.
    end_of_detector: i32,
    sample_rate: i32,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    ten_vad: [u64; 4],
}

/// `SherpaOnnxOfflineRecognizerConfig`, as far as Whisper needs it; what is left out is zero,
/// which stands for the default.
#[repr(C)]
struct RecognizerConfig {
    sample_rate: i32,
    feature_dim: i32,
    other_models: [u64; 5],
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    task: *const c_char,
    tail_paddings: i32,
    token_timestamps: i32,
    segment_timestamps: i32,
    tdnn: *const c_char,
    tokens: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    more_models: [u64; 52],
    decoding_method: *const c_char,
    rest: [u64; 11],
}

/// `SherpaOnnxSpeechSegment`.
#[repr(C)]
struct Speech {
    start: i64,
    samples: *mut f32,
    n: i32,
}

type Handle = *const c_void;

/// The functions of sherpa-onnx's C API (version 2.0.4) that find speech and write it down.
struct Recognizer {
    vad: Handle,
    recognizer: Handle,
    vad_accept: unsafe extern "C" fn(Handle, *const f32, i32),
    vad_empty: unsafe extern "C" fn(Handle) -> i32,
    vad_front: unsafe extern "C" fn(Handle) -> *const Speech,
    vad_pop: unsafe extern "C" fn(Handle),
    vad_flush: unsafe extern "C" fn(Handle),
    destroy_speech: unsafe extern "C" fn(*const Speech),
    create_stream: unsafe extern "C" fn(Handle) -> Handle,
    accept: unsafe extern "C" fn(Handle, i32, *const f32, i32),
    decode: unsafe extern "C" fn(Handle, Handle),
    /// The result starts with its text.
    result: unsafe extern "C" fn(Handle) -> *const *const c_char,
    destroy_result: unsafe extern "C" fn(*const *const c_char),
    destroy_stream: unsafe extern "C" fn(Handle),
}

impl Recognizer {
    /// Loads the library and the models. None is let go of: the process ends when it is done.
    fn load(job: &Job<'_>) -> Result<Self, String> {
        for file in [job.vad, job.encoder, job.decoder, job.tokens] {
            if !Path::new(file).is_file() {
                return Err(format!("no model at {file}"));
            }
        }
        let c = |text: &str| CString::new(text).map_err(|_| format!("not a path: {text}"));
        let (vad, encoder, decoder, tokens, language) = (c(job.vad)?, c(job.encoder)?, c(job.decoder)?, c(job.tokens)?, c(job.language)?);
        let library = Library::load(job.library)?;
        // SAFETY: each symbol is the function of that name in c-api.h of sherpa-onnx 2.0.4 (the
        // file's hash is checked before it gets here), declared here as it is there. The
        // configurations are laid out as there, and what they point to outlives the calls.
        unsafe {
            let create_vad = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const VadConfig, f32) -> Handle>(library.symbol(c"SherpaOnnxCreateVoiceActivityDetector")?);
            let create = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const RecognizerConfig) -> Handle>(library.symbol(c"SherpaOnnxCreateOfflineRecognizer")?);
            let mut this = Recognizer {
                vad: std::ptr::null(),
                recognizer: std::ptr::null(),
                vad_accept: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, *const f32, i32)>(library.symbol(c"SherpaOnnxVoiceActivityDetectorAcceptWaveform")?),
                vad_empty: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(library.symbol(c"SherpaOnnxVoiceActivityDetectorEmpty")?),
                vad_front: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> *const Speech>(library.symbol(c"SherpaOnnxVoiceActivityDetectorFront")?),
                vad_pop: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle)>(library.symbol(c"SherpaOnnxVoiceActivityDetectorPop")?),
                vad_flush: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle)>(library.symbol(c"SherpaOnnxVoiceActivityDetectorFlush")?),
                destroy_speech: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Speech)>(library.symbol(c"SherpaOnnxDestroySpeechSegment")?),
                create_stream: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> Handle>(library.symbol(c"SherpaOnnxCreateOfflineStream")?),
                accept: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, i32, *const f32, i32)>(library.symbol(c"SherpaOnnxAcceptWaveformOffline")?),
                decode: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, Handle)>(library.symbol(c"SherpaOnnxDecodeOfflineStream")?),
                result: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> *const *const c_char>(library.symbol(c"SherpaOnnxGetOfflineStreamResult")?),
                destroy_result: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const *const c_char)>(library.symbol(c"SherpaOnnxDestroyOfflineRecognizerResult")?),
                destroy_stream: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle)>(library.symbol(c"SherpaOnnxDestroyOfflineStream")?),
            };
            let cpu = c"cpu".as_ptr();
            // What the program this stands in for does by itself.
            let config = VadConfig {
                model: vad.as_ptr(),
                threshold: 0.5,
                min_silence: 0.5,
                min_speech: 0.25,
                window: WINDOW as i32,
                max_speech: 20.0,
                end_of_detector: 0,
                sample_rate: RATE as i32,
                num_threads: 1,
                provider: cpu,
                debug: 0,
                ten_vad: [0; 4],
            };
            this.vad = create_vad(&config, 60.0);
            if this.vad.is_null() {
                return Err(format!("cannot use the model at {}", job.vad));
            }
            let config = RecognizerConfig {
                sample_rate: RATE as i32,
                feature_dim: 80,
                other_models: [0; 5],
                encoder: encoder.as_ptr(),
                decoder: decoder.as_ptr(),
                language: language.as_ptr(),
                task: c"transcribe".as_ptr(),
                tail_paddings: -1,
                token_timestamps: 0,
                segment_timestamps: 0,
                tdnn: std::ptr::null(),
                tokens: tokens.as_ptr(),
                num_threads: 4,
                debug: 0,
                provider: cpu,
                more_models: [0; 52],
                decoding_method: c"greedy_search".as_ptr(),
                rest: [0; 11],
            };
            this.recognizer = create(&config);
            if this.recognizer.is_null() {
                return Err(format!("cannot use the model at {}", job.encoder));
            }
            Ok(this)
        }
    }

    /// Where the next stretch of speech is that was found by now, in samples.
    fn next_speech(&self) -> Option<(u64, u64)> {
        // SAFETY: the detector is the one that was made; what `vad_front` returns is read before
        // it is given back, and there is something in front, as `vad_empty` said.
        unsafe {
            if (self.vad_empty)(self.vad) != 0 {
                return None;
            }
            let front = (self.vad_front)(self.vad);
            let found = front.as_ref().map(|s| (s.start.max(0) as u64, s.start.max(0) as u64 + s.n.max(0) as u64));
            if !front.is_null() {
                (self.destroy_speech)(front);
            }
            (self.vad_pop)(self.vad);
            found
        }
    }

    fn text(&self, samples: &[f32]) -> String {
        // SAFETY: the pointers are the ones these functions made, the samples outlive the call,
        // and the text is copied before the result is given back.
        unsafe {
            let stream = (self.create_stream)(self.recognizer);
            if stream.is_null() {
                return String::new();
            }
            // A stretch is seconds long, so its length fits.
            (self.accept)(stream, RATE as i32, samples.as_ptr(), samples.len() as i32);
            (self.decode)(self.recognizer, stream);
            let result = (self.result)(stream);
            let mut text = String::new();
            if !result.is_null() {
                if !(*result).is_null() {
                    text = CStr::from_ptr(*result).to_string_lossy().into_owned();
                }
                (self.destroy_result)(result);
            }
            (self.destroy_stream)(stream);
            text
        }
    }

    /// Writes down all the speech in `wav`; `said` gets each stretch.
    fn listen<R: Read + Seek>(&self, wav: &mut Wav<R>, mut said: impl FnMut(u64, u64, &str) -> Result<(), String>) -> Result<(), String> {
        let (mut at, mut heard) = (0, 0);
        loop {
            let window = wav.samples(at, at + WINDOW as u64)?;
            let last = window.len() < WINDOW;
            // SAFETY: the detector is the one that was made, and the samples outlive the call.
            unsafe {
                if last { (self.vad_flush)(self.vad) } else { (self.vad_accept)(self.vad, window.as_ptr(), WINDOW as i32) }
            }
            while let Some((start, end)) = self.next_speech() {
                if end - start < SHORTEST {
                    continue;
                }
                let (from, to) = with_lead(start, end, heard);
                heard = end;
                let text = self.text(&wav.samples(from, to)?);
                if !text.trim().is_empty() {
                    said(start, end, &text)?;
                }
            }
            if last {
                return Ok(());
            }
            at += WINDOW as u64;
        }
    }
}

struct Job<'a> {
    library: &'a str,
    vad: &'a str,
    encoder: &'a str,
    decoder: &'a str,
    tokens: &'a str,
    language: &'a str,
    audio: &'a str,
}

/// One line of what is printed.
fn line(start: u64, end: u64, text: &str) -> String {
    let seconds = |samples: u64| samples as f64 / f64::from(RATE);
    format!("{:.3} -- {:.3}: {}", seconds(start), seconds(end), text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn run(args: &[String]) -> Result<(), String> {
    let [library, vad, encoder, decoder, tokens, language, audio] = args else {
        return Err("usage: recognize <library> <vad.onnx> <encoder.onnx> <decoder.onnx> <tokens.txt> <language> <audio.wav>".into());
    };
    let job = Job { library, vad, encoder, decoder, tokens, language, audio };
    let mut wav = Wav::open(File::open(job.audio).map_err(|e| format!("cannot open {}: {e}", job.audio))?)?;
    if wav.sample_rate != RATE {
        return Err(format!("the audio has {} samples a second, not {RATE}", wav.sample_rate));
    }
    let mut out = std::io::stdout();
    Recognizer::load(&job)?.listen(&mut wav, |start, end, text| {
        // Whoever waits for the end reads how far it is from each line.
        writeln!(out, "{}", line(start, end, text)).and_then(|()| out.flush()).map_err(|e| e.to_string())
    })
}

/// Runs `Tmee recognize` with `args` (those after `recognize`) and returns the exit code.
pub fn cli(args: &[String]) -> i32 {
    match run(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tmee recognize: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn speech_is_listened_to_from_a_little_before_it() {
        assert_eq!(with_lead(20_000, 50_000, 0), (15_200, 50_000));
        assert_eq!(with_lead(1_000, 50_000, 0), (0, 50_000), "the recording starts there");
        assert_eq!(with_lead(20_000, 50_000, 18_000), (18_000, 50_000), "no word is heard twice");
        assert_eq!(with_lead(20_000, 50_000, 20_000), (20_000, 50_000));
        assert_eq!(with_lead(20_000, 50_000, 21_000), (20_000, 50_000), "never less than what was found");
    }

    /// As a C compiler lays out `c-api.h` of version 2.0.4.
    #[test]
    fn the_configurations_are_laid_out_as_the_library_reads_them() {
        assert_eq!(size_of::<VadConfig>(), 88);
        assert_eq!((offset_of!(VadConfig, threshold), offset_of!(VadConfig, window), offset_of!(VadConfig, max_speech)), (8, 20, 24));
        assert_eq!((offset_of!(VadConfig, sample_rate), offset_of!(VadConfig, num_threads), offset_of!(VadConfig, provider)), (32, 36, 40));
        assert_eq!((offset_of!(VadConfig, debug), offset_of!(VadConfig, ten_vad)), (48, 56));
        assert_eq!(size_of::<RecognizerConfig>(), 640);
        assert_eq!((offset_of!(RecognizerConfig, feature_dim), offset_of!(RecognizerConfig, encoder), offset_of!(RecognizerConfig, tail_paddings)), (4, 48, 80));
        assert_eq!((offset_of!(RecognizerConfig, tdnn), offset_of!(RecognizerConfig, tokens), offset_of!(RecognizerConfig, num_threads)), (96, 104, 112));
        assert_eq!((offset_of!(RecognizerConfig, provider), offset_of!(RecognizerConfig, more_models), offset_of!(RecognizerConfig, decoding_method)), (120, 128, 544));
        assert_eq!((offset_of!(Speech, samples), offset_of!(Speech, n)), (8, 16));
    }

    #[test]
    fn a_line_is_what_the_review_reads() {
        assert_eq!(line(8_000, 24_016, " We ship\non Friday. "), "0.500 -- 1.501: We ship on Friday.");
    }

    #[test]
    fn what_is_missing_is_an_error_and_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("model.onnx");
        std::fs::write(&model, b"x").unwrap();
        let model = model.to_str().unwrap();
        let load = |library, vad| Recognizer::load(&Job { library, vad, encoder: model, decoder: model, tokens: model, language: "en", audio: "" }).err().unwrap();
        assert_eq!(load("lib", "/nonexistent/vad.onnx"), "no model at /nonexistent/vad.onnx");
        assert!(load("/nonexistent/lib.dylib", model).starts_with("cannot load /nonexistent/lib.dylib"));
        // A library without these functions: the system's own.
        assert!(load("/usr/lib/libSystem.B.dylib", model).contains("has no SherpaOnnx"));
        assert_eq!(cli(&["lib".into()]), 1);
    }
}
