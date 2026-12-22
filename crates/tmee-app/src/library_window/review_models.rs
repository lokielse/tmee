use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
};

struct Asset {
    tag: &'static str,
    name: &'static str,
    sha256: &'static str,
    // For archives, only unpack these paths relative to the top-level directory.
    members: &'static [(&'static str, &'static str)],
}

const RUNTIME: Asset = Asset {
    tag: "v2.0.4",
    name: "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts",
    sha256: "3cc8adbcccd438e6246c830ad27dff1bae7606fe83353a0af513b4c920dda824",
    members: &[
        (
            "bin/sherpa-onnx-offline-speaker-diarization",
            "bb9a76de132f468bec52174f5d5fdbc94bbd818d25070720d5e5bda24d31c3d4",
        ),
        (
            "bin/sherpa-onnx-vad-with-offline-asr",
            "962169e741d3ae854deb6f9c4578a54ae76debfe9fe78be657609a78dba5cfda",
        ),
        (
            "lib/libonnxruntime.dylib",
            "3567d114f7299d559993e536d605a6f46d7bc9d2542004accc80ee9bf5457f0b",
        ),
    ],
};

const WHISPER: Asset = Asset {
    tag: "asr-models",
    name: "sherpa-onnx-whisper-small",
    sha256: "486a46afbb7ba798507190ffe02fea2dd726049af212e774537efac6afb210a6",
    members: &[
        (
            "small-encoder.int8.onnx",
            "4cbe7b22fa9026b843b60a68640c747de05bafb1a11b57edc0e66c232d9f33a9",
        ),
        (
            "small-decoder.int8.onnx",
            "acad50b5c782696e91b55914cc5ab4f756f1532f76e22aa6fc615f39fb69a8ee",
        ),
        (
            "small-tokens.txt",
            "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126",
        ),
    ],
};

const VAD: Asset = Asset {
    tag: "asr-models",
    name: "silero_vad.onnx",
    sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
    members: &[],
};

const SEGMENTATION: Asset = Asset {
    tag: "speaker-segmentation-models",
    name: "sherpa-onnx-pyannote-segmentation-3-0",
    sha256: "24615ee884c897d9d2ba09bb4d30da6bb1b15e685065962db5b02e76e4996488",
    members: &[(
        "model.onnx",
        "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
    )],
};

const EMBEDDING: Asset = Asset {
    tag: "speaker-recongition-models",
    name: "wespeaker_en_voxceleb_resnet34_LM.onnx",
    sha256: "ce2c5db3fb2c438f1d58de35577c951bc27ea0d41ef74968de4a480a1a59e39b",
    members: &[],
};

pub(super) fn prepare(whisper: bool) -> Result<PathBuf, String> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Err("Local review requires Apple silicon.".into());
    }
    let root = PathBuf::from(std::env::var_os("HOME").ok_or("Cannot locate the home directory.")?)
        .join("Library/Application Support/Tmee/review-models");
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    // A file lock also serializes overlapping app instances and releases on crash.
    let lock = File::options()
        .create(true)
        .append(true)
        .open(root.join(".lock"))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let models = if whisper {
        [VAD, WHISPER]
    } else {
        [EMBEDDING, SEGMENTATION]
    };
    let stage = root.join(".install");
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| e.to_string())?;
    }
    for asset in std::iter::once(RUNTIME).chain(models) {
        if asset.valid(&root) {
            continue;
        }
        fs::create_dir(&stage).map_err(|e| e.to_string())?;
        let result = asset.install(&root, &stage);
        let _ = fs::remove_dir_all(&stage);
        result.map_err(|e| format!("Could not install {}: {e}", asset.name))?;
    }
    Ok(root)
}

impl Asset {
    fn valid(&self, root: &Path) -> bool {
        let path = root.join(self.name);
        if self.members.is_empty() {
            verify(&path, self.sha256).is_ok()
        } else {
            self.members
                .iter()
                .all(|(member, hash)| verify(&path.join(member), hash).is_ok())
        }
    }

    fn install(&self, root: &Path, stage: &Path) -> Result<(), String> {
        let archive = !self.members.is_empty();
        let mut filename = self.name.to_owned();
        if archive {
            filename.push_str(".tar.bz2");
        }
        let url = format!(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/{}/{filename}",
            self.tag
        );
        let download = stage.join(filename);
        run(Command::new("/usr/bin/curl")
            .args([
                "-q",
                "-fsSL",
                "--proto",
                "=https",
                "--retry",
                "2",
                "--connect-timeout",
                "20",
                "--speed-limit",
                "1024",
                "--speed-time",
                "60",
                "-o",
            ])
            .arg(&download)
            .arg(url))?;
        verify(&download, self.sha256)?;
        let target = root.join(self.name);
        if archive {
            run(Command::new("/usr/bin/tar")
                .current_dir(stage)
                .arg("-xf")
                .arg(&download)
                .args(
                    self.members
                        .iter()
                        .map(|(member, _)| format!("{}/{member}", self.name)),
                ))?;
            if !self.valid(stage) {
                return Err("Extracted files failed verification.".into());
            }
            if target.exists() {
                fs::rename(&target, stage.join("invalid")).map_err(|e| e.to_string())?;
            }
        }
        fs::rename(stage.join(self.name), target).map_err(|e| e.to_string())
    }
}

fn run(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn verify(path: &Path, expected: &str) -> Result<(), String> {
    if !path.is_file() {
        return Err("Missing model file.".into());
    }
    let digest = run(Command::new("/usr/bin/openssl")
        .args(["dgst", "-sha256"])
        .arg(path))?;
    if digest.split_whitespace().last() != Some(expected) {
        return Err("SHA-256 mismatch.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_download_before_extraction() {
        let path = std::env::temp_dir().join(format!("tmee-corrupt-{}", std::process::id()));
        fs::write(&path, b"truncated archive").unwrap();
        let result = verify(&path, RUNTIME.sha256);
        fs::remove_file(&path).unwrap();
        assert!(result.unwrap_err().contains("SHA-256"));
    }

    #[test]
    #[ignore = "downloads ~700 MB from GitHub; run with an isolated HOME"]
    fn installs_both_pipelines_and_reuses_runtime() {
        use std::os::unix::fs::MetadataExt;
        let root = prepare(false).unwrap();
        let runtime = root.join(RUNTIME.name).join(RUNTIME.members[0].0);
        let inode = fs::metadata(&runtime).unwrap().ino();
        assert!(root.join(SEGMENTATION.name).join("model.onnx").is_file());
        assert!(root.join(EMBEDDING.name).is_file());
        assert!(!root.join(WHISPER.name).exists());
        assert_eq!(prepare(true).unwrap(), root);
        assert_eq!(fs::metadata(runtime).unwrap().ino(), inode);
        assert!(root.join(VAD.name).is_file());
        assert_eq!(fs::read_dir(root.join(WHISPER.name)).unwrap().count(), 3);
    }
}
