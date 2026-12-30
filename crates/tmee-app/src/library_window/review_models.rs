//! The programs and models of the local second pass (`review`). They are downloaded from GitHub
//! on first use, checked against the SHA-256 written here and kept in Application Support.
//!
//! A first run fetches up to 670 MB, so a download says how far it is, can be cancelled, and goes
//! on where it stopped the next time.

use std::fs::{self, File};
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use tmee_ai::Cancel;

use crate::l10n::tr;

/// What cancelled work fails with. Nobody is told: they asked for it.
pub(super) const CANCELLED: &str = "Cancelled.";
/// What `prepare` fails with when something is missing that it may not download.
pub(super) const NOT_INSTALLED: &str = "Not installed.";
/// Unfinished downloads, kept to be continued.
const DOWNLOADS: &str = ".downloads";
/// How often a running program is looked at.
const POLL: Duration = Duration::from_millis(50);

/// How far the downloads of a first run are, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Progress {
    pub done: u64,
    pub total: u64,
}

struct Asset {
    tag: &'static str,
    name: &'static str,
    /// Of the download, in bytes.
    size: u64,
    sha256: &'static str,
    // For archives, only unpack these paths relative to the top-level directory.
    members: &'static [(&'static str, &'static str)],
}

const RUNTIME: Asset = Asset {
    tag: "v2.0.4",
    name: "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts",
    size: 30_081_908,
    sha256: "3cc8adbcccd438e6246c830ad27dff1bae7606fe83353a0af513b4c920dda824",
    members: &[
        ("bin/sherpa-onnx-offline-speaker-diarization", "bb9a76de132f468bec52174f5d5fdbc94bbd818d25070720d5e5bda24d31c3d4"),
        ("bin/sherpa-onnx-vad-with-offline-asr", "962169e741d3ae854deb6f9c4578a54ae76debfe9fe78be657609a78dba5cfda"),
        ("lib/libonnxruntime.dylib", "3567d114f7299d559993e536d605a6f46d7bc9d2542004accc80ee9bf5457f0b"),
        // What `Tmee voiceprints` loads. An installation from before it was needed lacks it, and
        // is downloaded once more.
        ("lib/libsherpa-onnx-c-api.dylib", "5c25bff7285fecacdbbb0a6b7be4e9eb3240b9e234adf9f00c34823992f88505"),
    ],
};

/// The library that makes an embedding of a voice, and the model it does that with, relative to
/// the folder `prepare` returns. Both are there after `prepare(None, …)`.
pub(super) const VOICE_LIBRARY: &str = "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts/lib/libsherpa-onnx-c-api.dylib";
pub(super) const VOICE_MODEL: &str = EMBEDDING.name;

const WHISPER: Asset = Asset {
    tag: "asr-models",
    name: "sherpa-onnx-whisper-small",
    size: 639_387_718,
    sha256: "486a46afbb7ba798507190ffe02fea2dd726049af212e774537efac6afb210a6",
    members: &[
        ("small-encoder.int8.onnx", "4cbe7b22fa9026b843b60a68640c747de05bafb1a11b57edc0e66c232d9f33a9"),
        ("small-decoder.int8.onnx", "acad50b5c782696e91b55914cc5ab4f756f1532f76e22aa6fc615f39fb69a8ee"),
        ("small-tokens.txt", "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126"),
    ],
};

/// Large v3 turbo: more accurate than Small, about two and a half times as slow, and it needs
/// about 2.5 GB of memory while it runs.
const WHISPER_TURBO: Asset = Asset {
    tag: "asr-models",
    name: "sherpa-onnx-whisper-turbo",
    size: 563_790_207,
    sha256: "b11acbbcd660b44a8e0df33724feb5aaa709cf65668f2823d59f656312544f22",
    members: &[
        ("turbo-encoder.int8.onnx", "b02dcdf54f348741e93fe732b67d933c8dcb6735655f710640143081db38878b"),
        ("turbo-decoder.int8.onnx", "20accd02388482eb3a46bd615631adfdc85e1eb2c7db9ea3f02a40ffe6b81547"),
        ("turbo-tokens.txt", "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126"),
    ],
};

const VAD: Asset = Asset { tag: "asr-models", name: "silero_vad.onnx", size: 643_854, sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6", members: &[] };

const SEGMENTATION: Asset = Asset {
    tag: "speaker-segmentation-models",
    name: "sherpa-onnx-pyannote-segmentation-3-0",
    size: 6_958_444,
    sha256: "24615ee884c897d9d2ba09bb4d30da6bb1b15e685065962db5b02e76e4996488",
    members: &[("model.onnx", "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079")],
};

const EMBEDDING: Asset = Asset {
    tag: "speaker-recongition-models",
    name: "wespeaker_en_voxceleb_resnet34_LM.onnx",
    size: 26_530_589,
    sha256: "ce2c5db3fb2c438f1d58de35577c951bc27ea0d41ef74968de4a480a1a59e39b",
    members: &[],
};

pub(super) use crate::settings::Whisper;

impl Whisper {
    fn asset(self) -> Asset {
        match self {
            Whisper::Small => WHISPER,
            Whisper::Turbo => WHISPER_TURBO,
        }
    }

    /// The model's encoder, decoder and tokens, relative to the folder `prepare` returns.
    pub(super) fn files(self) -> [String; 3] {
        let asset = self.asset();
        let file = |i: usize| format!("{}/{}", asset.name, asset.members[i].0);
        [file(0), file(1), file(2)]
    }
}

/// What a review needs: speaker identification (`None`), or a refinement with this Whisper.
fn assets(whisper: Option<Whisper>) -> Vec<Asset> {
    match whisper {
        None => vec![RUNTIME, EMBEDDING, SEGMENTATION],
        Some(model) => vec![RUNTIME, VAD, model.asset()],
    }
}

/// How much a first run of this review downloads, in megabytes.
pub(crate) fn first_run_mb(whisper: Option<Whisper>) -> u64 {
    (assets(whisper).iter().map(|a| a.size).sum::<u64>() + 500_000) / 1_000_000
}

/// Where the files come from.
#[derive(Clone)]
struct Source {
    /// The releases of a repository: a file is at `{base}/{tag}/{name}`.
    base: String,
    /// What curl may speak.
    proto: &'static str,
    /// How often curl tries again by itself.
    retries: u8,
}

impl Source {
    fn github() -> Self {
        Source { base: "https://github.com/k2-fsa/sherpa-onnx/releases/download".into(), proto: "=https", retries: 2 }
    }
}

#[cfg(test)]
thread_local! {
    /// Where a test keeps the programs and models instead, and what it downloads them from.
    static PLACE: std::cell::RefCell<Option<(PathBuf, Source)>> = const { std::cell::RefCell::new(None) };
}

/// On this thread the programs and models are looked for in `root` from now on, and there is
/// nowhere to download them from.
#[cfg(test)]
pub(crate) fn keep_in(root: &Path) {
    let nowhere = Source { base: "http://127.0.0.1:9".into(), proto: "=http", retries: 0 };
    PLACE.with(|p| *p.borrow_mut() = Some((root.to_owned(), nowhere)));
}

/// The files that a refinement with `whisper` runs with, relative to where they are kept.
#[cfg(test)]
pub(crate) fn files_of(whisper: Whisper) -> Vec<String> {
    let mut files: Vec<String> = RUNTIME.members.iter().map(|(member, _)| format!("{}/{member}", RUNTIME.name)).collect();
    files.push(VAD.name.into());
    files.extend(whisper.files());
    files
}

/// Where the programs and models are kept, and where they come from.
fn place() -> Result<(PathBuf, Source), String> {
    #[cfg(test)]
    if let Some(place) = PLACE.with(|p| p.borrow().clone()) {
        return Ok(place);
    }
    let home = std::env::var_os("HOME").ok_or(tr("Cannot locate the home directory."))?;
    Ok((PathBuf::from(home).join("Library/Application Support/Tmee/review-models"), Source::github()))
}

/// Installs what speaker identification (or, with `whisper`, a refinement with that model) needs
/// and is not there yet, and returns the folder it is in. `progress` is called while something is
/// downloaded, and not at all when nothing is missing. Blocks, for minutes on a first run.
///
/// Without `download` nothing is fetched: when something is missing or is not what it should be,
/// this fails with `NOT_INSTALLED` and leaves everything as it is.
pub(super) fn prepare(whisper: Option<Whisper>, download: bool, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Err(tr("Local review requires Apple silicon.").into());
    }
    let (root, source) = place()?;
    install(&root, download.then_some(&source), &assets(whisper), cancel, progress)?;
    Ok(root)
}

/// Whether the files of this review are there. Quick enough to ask while drawing, unlike
/// `prepare`, which reads all of them to check what is in them.
pub(crate) fn seems_installed(whisper: Option<Whisper>) -> bool {
    place().is_ok_and(|(root, _)| assets(whisper).iter().all(|a| a.present(&root)))
}

/// `source`: where what is missing comes from. `None`: from nowhere, and something missing is
/// `NOT_INSTALLED`.
fn install(root: &Path, source: Option<&Source>, assets: &[Asset], cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<(), String> {
    let Some(source) = source else {
        // Nothing is made, moved or removed here: not even the folder.
        let there = assets.iter().all(|a| a.valid(root, cancel));
        return if cancel.is_cancelled() {
            Err(CANCELLED.into())
        } else if there {
            Ok(())
        } else {
            Err(NOT_INSTALLED.into())
        };
    };
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    // A file lock also serializes overlapping app instances and releases on crash.
    let lock = File::options().create(true).append(true).open(root.join(".lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let stage = root.join(".install");
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| e.to_string())?;
    }
    let mut missing = Vec::new();
    for asset in assets {
        if !asset.valid(root, cancel) {
            missing.push(asset);
        }
        // A check that was cut short says "missing" as well.
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
    }
    let total = missing.iter().map(|a| a.size).sum();
    let mut before = 0;
    for asset in missing {
        fs::create_dir(&stage).map_err(|e| e.to_string())?;
        let result = asset.install(root, &stage, source, cancel, &mut |got| progress(Progress { done: before + got.min(asset.size), total }));
        let _ = fs::remove_dir_all(&stage);
        match result {
            Ok(()) => {}
            Err(_) if cancel.is_cancelled() => return Err(CANCELLED.into()),
            Err(e) => return Err(trf!("Could not install {name}: {error}", name = asset.name, error = e)),
        }
        before += asset.size;
        progress(Progress { done: before, total });
    }
    // Empty by now, unless another version of Tmee left something in it.
    let _ = fs::remove_dir(root.join(DOWNLOADS));
    Ok(())
}

impl Asset {
    /// The files are there, whatever is in them.
    fn present(&self, root: &Path) -> bool {
        let path = root.join(self.name);
        if self.members.is_empty() { path.is_file() } else { self.members.iter().all(|(member, _)| path.join(member).is_file()) }
    }

    fn valid(&self, root: &Path, cancel: &Cancel) -> bool {
        let path = root.join(self.name);
        if self.members.is_empty() { verify(&path, self.sha256, cancel).is_ok() } else { self.members.iter().all(|(member, hash)| verify(&path.join(member), hash, cancel).is_ok()) }
    }

    /// `at` gets how many bytes of the download are there.
    fn install(&self, root: &Path, stage: &Path, source: &Source, cancel: &Cancel, at: &mut dyn FnMut(u64)) -> Result<(), String> {
        let archive = !self.members.is_empty();
        let filename = if archive { format!("{}.tar.bz2", self.name) } else { self.name.to_owned() };
        let downloads = root.join(DOWNLOADS);
        fs::create_dir_all(&downloads).map_err(|e| e.to_string())?;
        let download = downloads.join(&filename);
        // All of it may be here already, when Tmee was quit before it was unpacked. Asking the
        // server for the rest of it would be an error then.
        let complete = fs::metadata(&download).is_ok_and(|m| m.len() >= self.size);
        if !complete || verify(&download, self.sha256, cancel).is_err() {
            if complete && !cancel.is_cancelled() {
                let _ = fs::remove_file(&download);
            }
            self.download(&format!("{}/{}/{filename}", source.base, self.tag), source, &download, cancel, at)?;
            if let Err(e) = verify(&download, self.sha256, cancel) {
                // Continuing it could not make it right.
                if !cancel.is_cancelled() {
                    let _ = fs::remove_file(&download);
                }
                return Err(e);
            }
        }
        at(self.size);
        let target = root.join(self.name);
        if !archive {
            return fs::rename(&download, target).map_err(|e| e.to_string());
        }
        let members = self.members.iter().map(|(member, _)| format!("{}/{member}", self.name));
        run(Command::new("/usr/bin/tar").current_dir(stage).arg("-xf").arg(&download).args(members), cancel, || {})?;
        if !self.valid(stage, cancel) {
            return Err(tr("Extracted files failed verification.").into());
        }
        if target.exists() {
            fs::rename(&target, stage.join("invalid")).map_err(|e| e.to_string())?;
        }
        fs::rename(stage.join(self.name), target).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&download);
        Ok(())
    }

    /// Fetches `url` to `to`, going on after what is there of it.
    fn download(&self, url: &str, source: &Source, to: &Path, cancel: &Cancel, at: &mut dyn FnMut(u64)) -> Result<(), String> {
        let got = || fs::metadata(to).map_or(0, |m| m.len());
        let mut fetch = || {
            at(got());
            let mut curl = Command::new("/usr/bin/curl");
            // Unbuffered: what has arrived is in the file, to be counted and to be kept when cancelled.
            curl.args(["-q", "-fsSL", "--no-buffer", "--proto", source.proto, "--retry", &source.retries.to_string()]);
            curl.args(["--connect-timeout", "20", "--speed-limit", "1024", "--speed-time", "60", "--continue-at", "-", "-o"]).arg(to).arg(url);
            run(&mut curl, cancel, || at(got())).map(drop)
        };
        match fetch() {
            // The server cannot continue a download (curl's errors 33 and 36): all of it again.
            Err(e) if (e.contains("(33)") || e.contains("(36)")) && !cancel.is_cancelled() => {
                fs::remove_file(to).map_err(|e| e.to_string())?;
                fetch()
            }
            other => other,
        }
    }
}

/// Runs `command` to its end and returns what it printed. `tick` is called again and again while
/// it runs. Cancelling kills it.
pub(super) fn run(command: &mut Command, cancel: &Cancel, tick: impl FnMut()) -> Result<String, String> {
    run_heard(command, cancel, tick, &|_| {})
}

/// As `run`, and `heard` gets each line the program prints as soon as it does, on either pipe.
pub(super) fn run_heard(command: &mut Command, cancel: &Cancel, mut tick: impl FnMut(), heard: &(dyn Fn(&str) + Sync)) -> Result<String, String> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    // Read while it runs: a program stops when nobody takes what it prints.
    fn all(pipe: Option<impl std::io::Read>, heard: &(dyn Fn(&str) + Sync)) -> Vec<u8> {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let mut pipe = BufReader::new(pipe);
            let mut from = 0;
            while pipe.read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {
                heard(String::from_utf8_lossy(&bytes[from..]).trim_end());
                from = bytes.len();
            }
        }
        bytes
    }
    std::thread::scope(|s| {
        let (out, err) = (s.spawn(move || all(out, heard)), s.spawn(move || all(err, heard)));
        let mut pause = Duration::from_millis(1);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if cancel.is_cancelled() => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CANCELLED.into());
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(e.to_string());
                }
            }
            tick();
            std::thread::sleep(pause);
            pause = (pause * 2).min(POLL);
        };
        let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        if !status.success() {
            return Err(String::from_utf8_lossy(&err).trim().to_owned());
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    })
}

fn verify(path: &Path, expected: &str, cancel: &Cancel) -> Result<(), String> {
    if !path.is_file() {
        return Err(tr("Missing model file.").into());
    }
    let digest = run(Command::new("/usr/bin/openssl").args(["dgst", "-sha256"]).arg(path), cancel, || {})?;
    if digest.split_whitespace().last() != Some(expected) {
        return Err(tr("SHA-256 mismatch.").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use super::*;

    /// A web server for a few files. It can stop in the middle of one, and hold the line or hang
    /// up there.
    struct Server {
        source: Source,
        files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        /// Where in a file each request started.
        asked_from: Arc<Mutex<Vec<u64>>>,
        /// How many requests there were, also for what it does not have.
        asked: Arc<AtomicU64>,
        /// No file is sent further than this.
        limit: Arc<AtomicU64>,
        /// At the limit: wait instead of hanging up.
        hold: Arc<AtomicBool>,
        /// Whether a download can be continued.
        ranges: Arc<AtomicBool>,
    }

    impl Server {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let s = Server {
                source: Source { base, proto: "=http", retries: 0 },
                files: Arc::default(),
                asked_from: Arc::default(),
                asked: Arc::default(),
                limit: Arc::new(AtomicU64::new(u64::MAX)),
                hold: Arc::default(),
                ranges: Arc::new(AtomicBool::new(true)),
            };
            let (files, asked_from, limit, hold, ranges) = (s.files.clone(), s.asked_from.clone(), s.limit.clone(), s.hold.clone(), s.ranges.clone());
            let asked = s.asked.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    asked.fetch_add(1, Ordering::SeqCst);
                    let (files, asked_from, limit, hold, ranges) = (files.clone(), asked_from.clone(), limit.clone(), hold.clone(), ranges.clone());
                    std::thread::spawn(move || {
                        let _ = serve(stream, &files, &asked_from, &limit, &hold, &ranges);
                    });
                }
            });
            s
        }

        /// A file to download, and the asset that names it.
        fn file(&self, name: &str, content: &[u8]) -> Asset {
            self.files.lock().unwrap().insert(format!("/models/{name}"), content.to_vec());
            asset(name, content, &[])
        }

        fn asked_from(&self) -> Vec<u64> {
            self.asked_from.lock().unwrap().clone()
        }
    }

    fn serve(mut stream: TcpStream, files: &Mutex<HashMap<String, Vec<u8>>>, asked_from: &Mutex<Vec<u64>>, limit: &AtomicU64, hold: &AtomicBool, ranges: &AtomicBool) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let (mut path, mut from) = (String::new(), 0u64);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(rest) = line.strip_prefix("GET ") {
                path = rest.split(' ').next().unwrap_or_default().to_owned();
            }
            if let Some(range) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                from = range.trim_end_matches('-').parse().unwrap_or(0);
            }
        }
        let Some(content) = files.lock().unwrap().get(&path).cloned() else {
            return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        if !ranges.load(Ordering::SeqCst) {
            from = 0;
        }
        asked_from.lock().unwrap().push(from);
        let len = content.len() as u64;
        let head = if from > 0 {
            format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{len}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", len - 1, len - from)
        } else {
            format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n")
        };
        stream.write_all(head.as_bytes())?;
        let end = len.min(limit.load(Ordering::SeqCst)).max(from);
        stream.write_all(&content[from as usize..end as usize])?;
        stream.flush()?;
        // Holds the line until the client hangs up.
        while end < len && hold.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
            if stream.write_all(b"").is_err() || stream.peek(&mut [0]).is_ok_and(|n| n == 0) {
                break;
            }
        }
        Ok(())
    }

    fn sha256(content: &[u8]) -> &'static str {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), content).unwrap();
        let digest = run(Command::new("/usr/bin/openssl").args(["dgst", "-sha256"]).arg(file.path()), &Cancel::default(), || {}).unwrap();
        digest.split_whitespace().last().unwrap().to_owned().leak()
    }

    fn asset(name: &str, content: &[u8], members: &'static [(&'static str, &'static str)]) -> Asset {
        Asset { tag: "models", name: name.to_owned().leak(), size: content.len() as u64, sha256: sha256(content), members }
    }

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// Installs and returns what was reported on the way.
    fn installed(root: &Path, server: &Server, assets: &[Asset]) -> (Result<(), String>, Vec<Progress>) {
        let mut seen = Vec::new();
        let result = install(root, Some(&server.source), assets, &Cancel::default(), &mut |p| seen.push(p));
        (result, seen)
    }

    #[test]
    fn rejects_invalid_download_before_extraction() {
        let path = std::env::temp_dir().join(format!("tmee-corrupt-{}", std::process::id()));
        fs::write(&path, b"truncated archive").unwrap();
        let result = verify(&path, RUNTIME.sha256, &Cancel::default());
        fs::remove_file(&path).unwrap();
        assert!(result.unwrap_err().contains("SHA-256"));
    }

    #[test]
    fn what_is_missing_is_downloaded_and_says_how_far_it_is() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let (small, big) = (bytes(3_000), bytes(200_000));
        let assets = [server.file("small.onnx", &small), server.file("big.onnx", &big)];

        let (result, seen) = installed(dir.path(), &server, &assets);
        assert_eq!(result, Ok(()));
        assert_eq!(fs::read(dir.path().join("small.onnx")).unwrap(), small);
        assert_eq!(fs::read(dir.path().join("big.onnx")).unwrap(), big);
        assert_eq!(seen.first(), Some(&Progress { done: 0, total: 203_000 }), "the size of all of it is known from the start");
        assert_eq!(seen.last(), Some(&Progress { done: 203_000, total: 203_000 }));
        assert!(seen.windows(2).all(|w| w[0].done <= w[1].done), "{seen:?}");
        assert!(!dir.path().join(DOWNLOADS).exists(), "nothing is left of the downloads");

        // Only what is missing is fetched the next time.
        fs::remove_file(dir.path().join("small.onnx")).unwrap();
        let asked = server.asked_from().len();
        let (result, seen) = installed(dir.path(), &server, &assets);
        assert_eq!((result, server.asked_from().len()), (Ok(()), asked + 1));
        assert_eq!(seen.last(), Some(&Progress { done: 3_000, total: 3_000 }));

        // And nothing when all of it is there: nothing is reported either.
        let (result, seen) = installed(dir.path(), &server, &assets);
        assert_eq!((result, server.asked_from().len(), seen), (Ok(()), asked + 1, Vec::new()));
    }

    #[test]
    fn a_cancelled_download_stops_at_once_and_is_continued_later() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let content = bytes(300_000);
        let assets = [server.file("model.onnx", &content)];
        server.limit.store(100_000, Ordering::SeqCst);
        server.hold.store(true, Ordering::SeqCst);

        let cancel = Cancel::default();
        let reached = Arc::new(AtomicU64::new(0));
        let result = std::thread::scope(|s| {
            let job = s.spawn(|| install(dir.path(), Some(&server.source), &assets, &cancel, &mut |p| reached.store(p.done, Ordering::SeqCst)));
            let started = Instant::now();
            while reached.load(Ordering::SeqCst) < 100_000 {
                assert!(started.elapsed() < Duration::from_secs(20), "the download never got to where the server stops");
                std::thread::sleep(Duration::from_millis(10));
            }
            let cancelled = Instant::now();
            cancel.cancel();
            let result = job.join().unwrap();
            assert!(cancelled.elapsed() < Duration::from_secs(2), "cancelling waits for nothing");
            result
        });
        assert_eq!(result, Err(CANCELLED.to_owned()));
        assert!(!dir.path().join("model.onnx").exists());

        // The second attempt asks for the rest only.
        server.limit.store(u64::MAX, Ordering::SeqCst);
        let (result, seen) = installed(dir.path(), &server, &assets);
        assert_eq!(result, Ok(()));
        assert_eq!(server.asked_from(), [0, 100_000], "nothing that had arrived was lost");
        assert_eq!(seen.first(), Some(&Progress { done: 100_000, total: 300_000 }), "what was fetched before counts");
        assert_eq!(fs::read(dir.path().join("model.onnx")).unwrap(), content);
    }

    #[test]
    fn a_download_that_breaks_off_is_an_error_that_names_the_file() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let content = bytes(50_000);
        let assets = [server.file("model.onnx", &content)];
        server.limit.store(20_000, Ordering::SeqCst);

        let (result, _) = installed(dir.path(), &server, &assets);
        let error = result.unwrap_err();
        assert!(error.starts_with("Could not install model.onnx: "), "{error}");
        assert!(!dir.path().join("model.onnx").exists(), "half a file is never installed");

        // A server that cannot continue a download sends all of it again.
        server.limit.store(u64::MAX, Ordering::SeqCst);
        server.ranges.store(false, Ordering::SeqCst);
        assert_eq!(installed(dir.path(), &server, &assets).0, Ok(()));
        assert_eq!(fs::read(dir.path().join("model.onnx")).unwrap(), content);
    }

    /// Tmee was quit after the download and before it was unpacked.
    #[test]
    fn a_finished_download_is_used_without_asking_for_it_again() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let content = bytes(40_000);
        let assets = [asset("model.onnx", &content, &[])];
        let kept = dir.path().join(DOWNLOADS);
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("model.onnx"), &content).unwrap();

        let (result, seen) = installed(dir.path(), &server, &assets);
        assert_eq!((result, server.asked_from()), (Ok(()), Vec::new()), "the server does not even have it");
        assert_eq!(seen, [Progress { done: 40_000, total: 40_000 }; 2]);
        assert_eq!(fs::read(dir.path().join("model.onnx")).unwrap(), content);

        // As long as it should be, but not what it should be: fetched from the start.
        fs::remove_file(dir.path().join("model.onnx")).unwrap();
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("model.onnx"), vec![7; 40_000]).unwrap();
        server.files.lock().unwrap().insert("/models/model.onnx".into(), content.clone());
        assert_eq!(installed(dir.path(), &server, &assets).0, Ok(()));
        assert_eq!(server.asked_from(), [0]);
        assert_eq!(fs::read(dir.path().join("model.onnx")).unwrap(), content);
    }

    #[test]
    fn a_download_with_other_content_is_thrown_away() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let expected = asset("model.onnx", &bytes(10_000), &[]);
        server.file("model.onnx", &vec![7; 10_000]);

        let (result, _) = installed(dir.path(), &server, &[expected]);
        assert_eq!(result, Err("Could not install model.onnx: SHA-256 mismatch.".to_owned()));
        assert!(!dir.path().join("model.onnx").exists());
        assert!(!dir.path().join(DOWNLOADS).join("model.onnx").exists(), "continuing it could not make it right");
    }

    #[test]
    fn an_archive_installs_only_the_files_named() {
        let (server, dir, pack) = (Server::start(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (model, extra) = (bytes(5_000), bytes(900));
        fs::create_dir(pack.path().join("pkg")).unwrap();
        fs::write(pack.path().join("pkg/model.onnx"), &model).unwrap();
        fs::write(pack.path().join("pkg/extra.bin"), &extra).unwrap();
        run(Command::new("/usr/bin/tar").current_dir(pack.path()).args(["-cjf", "pkg.tar.bz2", "pkg"]), &Cancel::default(), || {}).unwrap();
        let archive = fs::read(pack.path().join("pkg.tar.bz2")).unwrap();
        let members: &'static [(&'static str, &'static str)] = vec![("model.onnx", sha256(&model))].leak();
        server.files.lock().unwrap().insert("/models/pkg.tar.bz2".into(), archive.clone());

        let (result, _) = installed(dir.path(), &server, &[asset("pkg", &archive, members)]);
        assert_eq!(result, Ok(()));
        assert_eq!(fs::read(dir.path().join("pkg/model.onnx")).unwrap(), model);
        assert!(!dir.path().join("pkg/extra.bin").exists());
        assert!(!dir.path().join(DOWNLOADS).exists() && !dir.path().join(".install").exists());
    }

    #[test]
    fn without_a_download_what_is_missing_stays_missing() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let (small, big) = (bytes(3_000), bytes(20_000));
        let assets = [server.file("small.onnx", &small), server.file("big.onnx", &big)];
        let root = dir.path().join("models");
        let offline = |cancel: &Cancel| {
            let mut seen = Vec::new();
            let result = install(&root, None, &assets, cancel, &mut |p| seen.push(p));
            (result, seen)
        };
        assert_eq!(offline(&Cancel::default()), (Err(NOT_INSTALLED.to_owned()), Vec::new()));
        assert!(!root.exists(), "not even its folder is made");
        // One of the two is not enough.
        assert_eq!(installed(&root, &server, &assets[..1]).0, Ok(()));
        assert_eq!(offline(&Cancel::default()).0, Err(NOT_INSTALLED.to_owned()));
        assert_eq!(installed(&root, &server, &assets).0, Ok(()));
        let asked = server.asked_from().len();
        assert_eq!(offline(&Cancel::default()), (Ok(()), Vec::new()));
        // A file that is not what it should be is missing as well, and is left alone.
        fs::write(root.join("big.onnx"), vec![7; 20_000]).unwrap();
        assert_eq!(offline(&Cancel::default()).0, Err(NOT_INSTALLED.to_owned()));
        assert_eq!(fs::read(root.join("big.onnx")).unwrap(), vec![7; 20_000]);
        assert!(!root.join(DOWNLOADS).exists() && !root.join(".install").exists());
        assert_eq!(server.asked_from().len(), asked, "the server was never asked");
        // Stopped while it looked: that is what it says.
        let cancel = Cancel::default();
        cancel.cancel();
        assert_eq!(offline(&cancel).0, Err(CANCELLED.to_owned()));
    }

    #[test]
    fn a_review_seems_installed_when_all_its_files_are_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("review-models");
        keep_in(&root);
        assert!(!seems_installed(Some(Whisper::Small)) && !seems_installed(None));
        for (i, file) in files_of(Whisper::Small).iter().enumerate() {
            assert!(!seems_installed(Some(Whisper::Small)), "{file} is still missing");
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Whatever is in them: `prepare` is what reads them.
            fs::write(&path, [i as u8]).unwrap();
        }
        assert!(seems_installed(Some(Whisper::Small)));
        assert!(!seems_installed(Some(Whisper::Turbo)) && !seems_installed(None), "other reviews have other files");
        // A folder where a file should be is no file.
        fs::remove_file(root.join(VAD.name)).unwrap();
        fs::create_dir(root.join(VAD.name)).unwrap();
        assert!(!seems_installed(Some(Whisper::Small)));
    }

    /// The whole way from `prepare`: what may not download does not get as far as a server.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn preparing_without_a_download_fetches_nothing() {
        let (server, dir) = (Server::start(), tempfile::tempdir().unwrap());
        let root = dir.path().join("review-models");
        PLACE.with(|p| *p.borrow_mut() = Some((root.clone(), server.source.clone())));
        for whisper in [Some(Whisper::Small), Some(Whisper::Turbo), None] {
            let result = prepare(whisper, false, &Cancel::default(), &mut |_| panic!("nothing is downloaded"));
            assert_eq!(result, Err(NOT_INSTALLED.to_owned()));
        }
        assert!(!root.exists() && server.asked.load(Ordering::SeqCst) == 0, "nothing was made and nobody was asked");
        // With a download it asks this server, which has nothing of it.
        let error = prepare(Some(Whisper::Small), true, &Cancel::default(), &mut |_| {}).unwrap_err();
        assert!(error.starts_with(&format!("Could not install {}: ", RUNTIME.name)), "{error}");
        assert!(server.asked.load(Ordering::SeqCst) > 0);
    }

    #[test]
    fn a_first_run_downloads_what_its_review_needs() {
        let names = |whisper| assets(whisper).iter().map(|a| a.name).collect::<Vec<_>>();
        assert_eq!(names(None), [RUNTIME.name, EMBEDDING.name, SEGMENTATION.name]);
        assert_eq!(names(Some(Whisper::Small)), [RUNTIME.name, VAD.name, "sherpa-onnx-whisper-small"]);
        assert_eq!(names(Some(Whisper::Turbo)), [RUNTIME.name, VAD.name, "sherpa-onnx-whisper-turbo"]);
        assert_eq!([first_run_mb(None), first_run_mb(Some(Whisper::Small)), first_run_mb(Some(Whisper::Turbo))], [64, 670, 595]);
    }

    /// What is run was checked: a model's files are the ones its download is unpacked to.
    #[test]
    fn a_model_runs_from_the_files_that_were_verified() {
        for model in [Whisper::Small, Whisper::Turbo] {
            let asset = model.asset();
            let verified: Vec<String> = asset.members.iter().map(|(file, _)| format!("{}/{file}", asset.name)).collect();
            assert_eq!(model.files().to_vec(), verified);
        }
    }

    #[test]
    fn voices_are_listened_to_with_files_that_were_verified() {
        let verified: Vec<String> = RUNTIME.members.iter().map(|(file, _)| format!("{}/{file}", RUNTIME.name)).collect();
        assert!(verified.contains(&VOICE_LIBRARY.to_owned()), "{verified:?}");
        assert_eq!(VOICE_MODEL, EMBEDDING.name);
        // Both come with telling the speakers apart, which is when they are needed.
        let names: Vec<_> = assets(None).iter().map(|a| a.name).collect();
        assert!(names.contains(&RUNTIME.name) && names.contains(&EMBEDDING.name));
    }

    #[test]
    #[ignore = "downloads ~600 MB from GitHub; run with an isolated HOME"]
    fn installs_whisper_turbo() {
        let root = prepare(Some(Whisper::Turbo), true, &Cancel::default(), &mut |_| {}).unwrap();
        for file in Whisper::Turbo.files() {
            assert!(root.join(file).is_file());
        }
    }

    #[test]
    #[ignore = "downloads ~700 MB from GitHub; run with an isolated HOME"]
    fn installs_both_pipelines_and_reuses_runtime() {
        use std::os::unix::fs::MetadataExt;
        let quiet = |whisper| prepare(whisper, true, &Cancel::default(), &mut |_| {});
        let root = quiet(None).unwrap();
        let runtime = root.join(RUNTIME.name).join(RUNTIME.members[0].0);
        let inode = fs::metadata(&runtime).unwrap().ino();
        assert!(root.join(SEGMENTATION.name).join("model.onnx").is_file());
        assert!(root.join(EMBEDDING.name).is_file());
        assert!(!root.join(WHISPER.name).exists());
        assert_eq!(quiet(Some(Whisper::Small)).unwrap(), root);
        assert_eq!(fs::metadata(runtime).unwrap().ino(), inode);
        assert!(root.join(VAD.name).is_file());
        assert_eq!(fs::read_dir(root.join(WHISPER.name)).unwrap().count(), 3);
    }
}
