//! `tmee-app voiceprints` listens to the speakers of a recording instead of running the app.

use std::process::Command;

fn voiceprints(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tmee-app")).arg("voiceprints").args(args).output().unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn voiceprints_subcommand_says_what_it_needs() {
    let (code, printed, said) = voiceprints(&["lib.dylib", "model.onnx"]);
    assert_eq!(code, Some(1));
    assert_eq!(printed, "");
    assert!(said.starts_with("tmee voiceprints: usage: "), "{said}");
}

#[test]
fn voiceprints_subcommand_refuses_what_it_cannot_listen_to() {
    let d = tempfile::tempdir().unwrap();
    let audio = d.path().join("audio.wav");
    std::fs::write(&audio, b"this is not audio").unwrap();
    let (code, printed, said) = voiceprints(&["lib.dylib", "model.onnx", audio.to_str().unwrap(), "speaker_00=0-5000"]);
    assert_eq!((code, printed.as_str()), (Some(1), ""));
    assert_eq!(said, "tmee voiceprints: the audio is not a WAV file\n");
}
