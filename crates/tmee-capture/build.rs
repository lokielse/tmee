use std::path::PathBuf;
use std::process::Command;

fn main() {
    #[cfg(target_os = "macos")]
    link_tmeekit();
}

#[cfg(target_os = "macos")]
fn link_tmeekit() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let pkg = manifest.join("../../macos/TmeeKit").canonicalize().expect("macos/TmeeKit missing");

    let status = Command::new("swift")
        .args(["build", "-c", "release", "--package-path"])
        .arg(&pkg)
        .status()
        .expect("failed to run `swift build` (install Command Line Tools: xcode-select --install)");
    assert!(status.success(), "swift build failed");

    println!("cargo:rustc-link-search=native={}", pkg.join(".build/release").display());
    println!("cargo:rustc-link-lib=static=TmeeKit");

    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    let out = Command::new("xcrun").args(["--find", "swift"]).output().expect("xcrun --find swift failed");
    let swift_bin = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    if let Some(dir) = swift_bin.parent() {
        println!("cargo:rustc-link-search=native={}", dir.join("../lib/swift/macosx").display());
    }
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");

    for fw in ["Foundation", "CoreAudio", "AVFoundation", "ScreenCaptureKit", "CoreMedia", "AudioToolbox", "AppKit", "UserNotifications", "Speech", "Translation"] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
    println!("cargo:rerun-if-changed=../../macos/TmeeKit/Sources");
    println!("cargo:rerun-if-changed=../../macos/TmeeKit/Package.swift");
}
