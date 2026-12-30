//! `Tmee voiceprints …`: what the speakers of a recording sound like.
//!
//! The app runs itself with this after it told the speakers of a recording apart, so that the
//! model runs in a process of its own: one that can be stopped, and that takes nothing with it
//! when it fails. The model's code is sherpa-onnx's library, one of the files of the local review
//! (`library_window::review_models`), loaded here and nowhere else.
//!
//! ```text
//! Tmee voiceprints <libsherpa-onnx-c-api.dylib> <model.onnx> <audio.wav> <speaker>=<from>-<to>[,<from>-<to>…] …
//! ```
//!
//! `audio.wav` is 16-bit PCM with one channel; `from` and `to` are milliseconds in it. For each
//! speaker with enough speech one line is printed: the speaker, then the numbers of the embedding.

use std::ffi::{CStr, CString, c_char, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// What is to be done: `(speaker, [(from_ms, to_ms)])` for each speaker.
#[derive(Debug, PartialEq)]
struct Job<'a> {
    library: &'a str,
    model: &'a str,
    audio: &'a str,
    speakers: Vec<(&'a str, Vec<(u64, u64)>)>,
}

fn parse(args: &[String]) -> Result<Job<'_>, String> {
    let [library, model, audio, speakers @ ..] = args else {
        return Err("usage: voiceprints <library> <model> <audio.wav> <speaker>=<from>-<to>[,…] …".into());
    };
    let speakers = speakers
        .iter()
        .map(|arg| {
            let bad = || format!("not <speaker>=<from>-<to>[,…]: {arg}");
            let (speaker, ranges) = arg.split_once('=').filter(|(s, _)| !s.is_empty() && !s.contains(char::is_whitespace)).ok_or_else(bad)?;
            let ranges = ranges
                .split(',')
                .map(|range| {
                    let (from, to) = range.split_once('-')?;
                    let (from, to) = (from.parse::<u64>().ok()?, to.parse::<u64>().ok()?);
                    (from < to).then_some((from, to))
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(bad)?;
            Ok((speaker, ranges))
        })
        .collect::<Result<_, String>>()?;
    Ok(Job { library, model, audio, speakers })
}

/// The samples of a WAV file, read where they are asked for: a long recording is not held whole.
pub(crate) struct Wav<R> {
    from: R,
    /// Where the samples start in the file, and how many bytes of them there are.
    data: (u64, u64),
    pub(crate) sample_rate: u32,
}

impl<R: Read + Seek> Wav<R> {
    pub(crate) fn open(mut from: R) -> Result<Self, String> {
        let io = |e: std::io::Error| format!("cannot read the audio: {e}");
        let mut head = [0u8; 12];
        from.read_exact(&mut head).map_err(io)?;
        if &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
            return Err("the audio is not a WAV file".into());
        }
        let (mut format, mut at) = (None, 12u64);
        loop {
            let mut chunk = [0u8; 8];
            from.seek(SeekFrom::Start(at)).map_err(io)?;
            from.read_exact(&mut chunk).map_err(|_| "the WAV file has no samples".to_owned())?;
            let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
            match &chunk[..4] {
                b"fmt " => {
                    let mut f = [0u8; 16];
                    from.read_exact(&mut f).map_err(io)?;
                    let (tag, channels, bits) = (u16::from_le_bytes([f[0], f[1]]), u16::from_le_bytes([f[2], f[3]]), u16::from_le_bytes([f[14], f[15]]));
                    if tag != 1 || channels != 1 || bits != 16 {
                        return Err("the WAV file is not 16-bit PCM with one channel".into());
                    }
                    format = Some(u32::from_le_bytes([f[4], f[5], f[6], f[7]]));
                }
                b"data" => {
                    let sample_rate = format.filter(|rate| *rate > 0).ok_or("the WAV file does not say what its samples are")?;
                    return Ok(Wav { from, data: (at + 8, size), sample_rate });
                }
                _ => {}
            }
            // A chunk of an odd size is followed by a byte of padding.
            at += 8 + size + size % 2;
        }
    }

    /// The samples from `from_ms` to `to_ms`, as far as the file has them.
    fn read(&mut self, from_ms: u64, to_ms: u64) -> Result<Vec<f32>, String> {
        let at = |ms: u64| ms.saturating_mul(u64::from(self.sample_rate)) / 1000;
        self.samples(at(from_ms), at(to_ms))
    }

    /// The samples from the one numbered `from` to before `to`, as far as the file has them.
    pub(crate) fn samples(&mut self, from: u64, to: u64) -> Result<Vec<f32>, String> {
        let (start, len) = self.data;
        let at = |sample: u64| sample.saturating_mul(2).min(len / 2 * 2);
        let (a, b) = (at(from), at(to));
        let mut bytes = vec![0u8; (b.saturating_sub(a)) as usize];
        self.from.seek(SeekFrom::Start(start + a)).and_then(|_| self.from.read_exact(&mut bytes)).map_err(|e| format!("cannot read the audio: {e}"))?;
        Ok(bytes.as_chunks::<2>().0.iter().map(|s| f32::from(i16::from_le_bytes(*s)) / 32768.0).collect())
    }
}

/// sherpa-onnx's library. It is not let go of: the process ends when it is done.
pub(crate) struct Library {
    handle: *mut c_void,
    path: String,
}

impl Library {
    pub(crate) fn load(path: &str) -> Result<Self, String> {
        let name = CString::new(path).map_err(|_| format!("not a path: {path}"))?;
        // SAFETY: `name` is a C string; loading runs the library's initializers, which is what
        // this process is for.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: `dlerror` returns null or a C string that stays until the next call.
            let why = unsafe {
                let e = libc::dlerror();
                if e.is_null() { String::new() } else { CStr::from_ptr(e).to_string_lossy().into_owned() }
            };
            return Err(format!("cannot load {path}: {why}"));
        }
        Ok(Library { handle, path: path.to_owned() })
    }

    pub(crate) fn symbol(&self, name: &CStr) -> Result<*mut c_void, String> {
        // SAFETY: `handle` is a loaded library and `name` a C string.
        let p = unsafe { libc::dlsym(self.handle, name.as_ptr()) };
        if p.is_null() { Err(format!("{} has no {}", self.path, name.to_string_lossy())) } else { Ok(p) }
    }
}

/// `SherpaOnnxSpeakerEmbeddingExtractorConfig` of sherpa-onnx's `c-api.h`.
#[repr(C)]
struct Config {
    model: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

/// The functions of sherpa-onnx's C API (version 2.0.4) that make an embedding of speech.
struct Extractor {
    extractor: *const c_void,
    dim: usize,
    create_stream: unsafe extern "C" fn(*const c_void) -> *const c_void,
    accept: unsafe extern "C" fn(*const c_void, i32, *const f32, i32),
    finished: unsafe extern "C" fn(*const c_void),
    is_ready: unsafe extern "C" fn(*const c_void, *const c_void) -> i32,
    compute: unsafe extern "C" fn(*const c_void, *const c_void) -> *const f32,
    destroy_embedding: unsafe extern "C" fn(*const f32),
    destroy_stream: unsafe extern "C" fn(*const c_void),
}

impl Extractor {
    /// Loads the library and the model. Neither is let go of: the process ends when it is done.
    fn load(library: &str, model: &str) -> Result<Self, String> {
        let model_path = CString::new(model).map_err(|_| format!("not a path: {model}"))?;
        if !Path::new(model).is_file() {
            return Err(format!("no model at {model}"));
        }
        let library = Library::load(library)?;
        let symbol = |name| library.symbol(name);
        // SAFETY: each symbol is the function of that name in c-api.h of sherpa-onnx 2.0.4 (the
        // file's hash is checked before it gets here), declared here as it is there.
        unsafe {
            let create = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Config) -> *const c_void>(symbol(c"SherpaOnnxCreateSpeakerEmbeddingExtractor")?);
            let dim = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void) -> i32>(symbol(c"SherpaOnnxSpeakerEmbeddingExtractorDim")?);
            let mut this = Extractor {
                extractor: std::ptr::null(),
                dim: 0,
                create_stream: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void) -> *const c_void>(symbol(c"SherpaOnnxSpeakerEmbeddingExtractorCreateStream")?),
                accept: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void, i32, *const f32, i32)>(symbol(c"SherpaOnnxOnlineStreamAcceptWaveform")?),
                finished: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void)>(symbol(c"SherpaOnnxOnlineStreamInputFinished")?),
                is_ready: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void, *const c_void) -> i32>(symbol(c"SherpaOnnxSpeakerEmbeddingExtractorIsReady")?),
                compute: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void, *const c_void) -> *const f32>(symbol(c"SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding")?),
                destroy_embedding: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const f32)>(symbol(c"SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding")?),
                destroy_stream: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void)>(symbol(c"SherpaOnnxDestroyOnlineStream")?),
            };
            let config = Config { model: model_path.as_ptr(), num_threads: 2, debug: 0, provider: c"cpu".as_ptr() };
            this.extractor = create(&config);
            if this.extractor.is_null() {
                return Err(format!("cannot use the model at {model}"));
            }
            this.dim = usize::try_from(dim(this.extractor)).ok().filter(|d| *d > 0).ok_or("the model makes no embedding")?;
            Ok(this)
        }
    }

    /// The embedding of the speech in `parts`, which have `sample_rate` samples a second; `None`
    /// when that is too little to tell a voice from.
    fn embed(&self, parts: &[Vec<f32>], sample_rate: u32) -> Option<Vec<f32>> {
        // SAFETY: the pointers are the ones these functions made, the samples outlive each call,
        // and `compute` returns `dim` numbers, which are copied before they are given back.
        unsafe {
            let stream = (self.create_stream)(self.extractor);
            if stream.is_null() {
                return None;
            }
            for part in parts {
                // A part is seconds long, so its length fits.
                (self.accept)(stream, sample_rate as i32, part.as_ptr(), part.len() as i32);
            }
            (self.finished)(stream);
            let mut embedding = None;
            if (self.is_ready)(self.extractor, stream) != 0 {
                let v = (self.compute)(self.extractor, stream);
                if !v.is_null() {
                    embedding = Some(std::slice::from_raw_parts(v, self.dim).to_vec());
                    (self.destroy_embedding)(v);
                }
            }
            (self.destroy_stream)(stream);
            embedding.filter(|e| e.iter().all(|v| v.is_finite()))
        }
    }
}

/// One line of what is printed: the speaker and their embedding.
fn line(speaker: &str, embedding: &[f32]) -> String {
    let mut line = speaker.to_owned();
    for v in embedding {
        line.push(' ');
        line += &v.to_string();
    }
    line
}

fn run(args: &[String]) -> Result<(), String> {
    let job = parse(args)?;
    let mut wav = Wav::open(File::open(job.audio).map_err(|e| format!("cannot open {}: {e}", job.audio))?)?;
    let extractor = Extractor::load(job.library, job.model)?;
    for (speaker, ranges) in &job.speakers {
        let parts = ranges.iter().map(|&(from, to)| wav.read(from, to)).collect::<Result<Vec<_>, _>>()?;
        if let Some(embedding) = extractor.embed(&parts, wav.sample_rate) {
            println!("{}", line(speaker, &embedding));
        }
    }
    Ok(())
}

/// Runs `Tmee voiceprints` with `args` (those after `voiceprints`) and returns the exit code.
pub fn cli(args: &[String]) -> i32 {
    match run(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tmee voiceprints: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A WAV file of `samples` with a chunk of `extra` bytes before them.
    fn wav(sample_rate: u32, channels: u16, bits: u16, extra: usize, samples: &[i16]) -> Vec<u8> {
        let mut f = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        f.extend(16u32.to_le_bytes());
        f.extend(1u16.to_le_bytes());
        f.extend(channels.to_le_bytes());
        f.extend(sample_rate.to_le_bytes());
        f.extend((sample_rate * u32::from(channels) * u32::from(bits) / 8).to_le_bytes());
        f.extend((channels * bits / 8).to_le_bytes());
        f.extend(bits.to_le_bytes());
        f.extend(b"LIST");
        f.extend((extra as u32).to_le_bytes());
        f.extend(vec![7u8; extra + extra % 2]);
        f.extend(b"data");
        f.extend((samples.len() as u32 * 2).to_le_bytes());
        f.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        f
    }

    #[test]
    fn the_speakers_and_their_ranges_are_read_from_the_arguments() {
        let a = args(&["lib.dylib", "model.onnx", "a.wav", "speaker_00=0-1500,4000-9000", "speaker_01=1500-4000"]);
        let job = parse(&a).unwrap();
        assert_eq!((job.library, job.model, job.audio), ("lib.dylib", "model.onnx", "a.wav"));
        assert_eq!(job.speakers, [("speaker_00", vec![(0, 1500), (4000, 9000)]), ("speaker_01", vec![(1500, 4000)])]);
        assert!(parse(&args(&["lib", "model", "a.wav"])).unwrap().speakers.is_empty());
        assert!(parse(&args(&["lib", "model"])).is_err());
        for bad in ["speaker_00", "=0-1", "a b=0-1", "s=", "s=5-5", "s=9-1", "s=1-2,", "s=1-x", "s=-1-2"] {
            assert!(parse(&args(&["lib", "model", "a.wav", bad])).is_err(), "{bad}");
        }
    }

    #[test]
    fn samples_are_read_where_they_are_asked_for() {
        // Ten samples in a second: each is a tenth of a second.
        let samples: Vec<i16> = (0..10).map(|i| i * 3276).collect();
        for extra in [0, 3, 10] {
            let mut w = Wav::open(Cursor::new(wav(10, 1, 16, extra, &samples))).unwrap();
            assert_eq!(w.sample_rate, 10);
            assert_eq!(w.read(200, 500).unwrap(), [6552.0 / 32768.0, 9828.0 / 32768.0, 13104.0 / 32768.0]);
            assert_eq!(w.read(0, 100).unwrap(), [0.0]);
            assert_eq!(w.read(800, 5000).unwrap().len(), 2, "as far as the file goes");
            assert!(w.read(5000, 6000).unwrap().is_empty());
        }
    }

    #[test]
    fn a_file_that_is_not_what_was_asked_for_is_refused() {
        let open = |bytes: Vec<u8>| Wav::open(Cursor::new(bytes)).map(|_| ()).unwrap_err();
        assert_eq!(open(b"not a wav file at all".to_vec()), "the audio is not a WAV file");
        assert_eq!(open(wav(16_000, 2, 16, 0, &[1, 2])), "the WAV file is not 16-bit PCM with one channel");
        assert_eq!(open(wav(16_000, 1, 8, 0, &[1, 2])), "the WAV file is not 16-bit PCM with one channel");
        let mut float = wav(16_000, 1, 16, 0, &[1, 2]);
        float[20] = 3;
        assert_eq!(open(float), "the WAV file is not 16-bit PCM with one channel");
        let mut video = wav(16_000, 1, 16, 0, &[1, 2]);
        video[8..12].copy_from_slice(b"AVI ");
        assert_eq!(open(video), "the audio is not a WAV file");
        let mut cut = wav(16_000, 1, 16, 0, &[1, 2]);
        cut.truncate(40);
        assert_eq!(open(cut), "the WAV file has no samples");
        assert_eq!(open(wav(0, 1, 16, 0, &[1, 2])), "the WAV file does not say what its samples are");
        assert_eq!(open(b"RIFF\0\0\0\0WAVEdata\x04\0\0\0\x01\0\x02\0".to_vec()), "the WAV file does not say what its samples are");
    }

    #[test]
    fn a_line_is_the_speaker_and_the_numbers() {
        assert_eq!(line("speaker_01", &[0.5, -1.25, 3e-7]), "speaker_01 0.5 -1.25 0.0000003");
    }

    #[test]
    fn a_library_that_is_not_there_is_an_error_and_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("model.onnx");
        std::fs::write(&model, b"x").unwrap();
        let e = Extractor::load("/nonexistent/libsherpa-onnx-c-api.dylib", model.to_str().unwrap()).err().unwrap();
        assert!(e.starts_with("cannot load /nonexistent/libsherpa-onnx-c-api.dylib"), "{e}");
        // A library without these functions: the system's own.
        let e = Extractor::load("/usr/lib/libSystem.B.dylib", model.to_str().unwrap()).err().unwrap();
        assert!(e.contains("has no SherpaOnnx"), "{e}");
        assert_eq!(cli(&args(&["lib", "model"])), 1);
    }
}
