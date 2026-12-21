//! Live macOS audio capture tests. The ignored ones need System Audio Recording and Microphone
//! permissions for the process running them (a granted terminal, or the bundled test runner):
//! `cargo test -p tmee-capture --test macos_audio -- --include-ignored`
#![cfg(target_os = "macos")]

use std::time::{Duration, Instant};

use tmee_capture::macos::{MicCapture, SystemAudioCapture, list_input_devices};
use tmee_capture::source::AudioSource;
use tmee_model::{AudioFrame, FrameBus, TrackKind};

/// Drains `rx` for `dur`, returning every frame received.
fn collect(rx: &crossbeam_channel::Receiver<AudioFrame>, dur: Duration) -> Vec<AudioFrame> {
    let deadline = Instant::now() + dur;
    let mut out = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(f) = rx.recv_timeout(left) {
            out.push(f);
        }
    }
    out
}

/// Waits up to `first_within` for the first frame, then collects for `dur` more. Opening a
/// Bluetooth headset's mic switches it from A2DP to HFP, which delays the first input buffer by
/// about 3 s on the development machine (0.5 s when the headset is already in HFP).
fn collect_after_first(rx: &crossbeam_channel::Receiver<AudioFrame>, first_within: Duration, dur: Duration) -> Vec<AudioFrame> {
    let started = Instant::now();
    let Ok(first) = rx.recv_timeout(first_within) else {
        return Vec::new();
    };
    eprintln!("first mic frame after {:?}", started.elapsed());
    let mut out = vec![first];
    out.extend(collect(rx, dur));
    out
}

fn assert_frames_match(frames: &[AudioFrame], kind: TrackKind, (rate, ch): (u32, u16)) {
    for f in frames {
        assert_eq!(f.track, kind);
        assert_eq!((f.sample_rate, f.channels), (rate, ch), "frames must use the fixed source format");
        assert_eq!(f.samples.len() % ch as usize, 0, "partial interleaved frame");
        assert!(f.host_time_ns > 0);
    }
}

#[test]
fn list_input_devices_has_one_default() {
    let devices = list_input_devices();
    assert!(!devices.is_empty(), "no input devices listed");
    let defaults = devices.iter().filter(|d| d.is_default).count();
    assert_eq!(defaults, 1, "expected exactly one default input device: {devices:?}");
    for d in &devices {
        assert!(!d.uid.is_empty() && !d.name.is_empty(), "{d:?}");
    }
}

#[test]
fn sources_report_fixed_formats() {
    let sys = SystemAudioCapture::new();
    assert_eq!((sys.kind(), sys.format()), (TrackKind::System, (48_000, 2)));
    let mic = MicCapture::new(None, false);
    assert_eq!((mic.kind(), mic.format()), (TrackKind::Mic, (48_000, 1)));
}

#[test]
#[ignore = "needs System Audio Recording permission and an audio output device"]
fn system_tap_receives_frames_while_audio_plays() {
    let bus = FrameBus::new();
    let rx = bus.subscribe(4096);
    let mut cap = SystemAudioCapture::new();
    let format = cap.format();
    cap.start(bus).expect("start system tap");
    let mut say = std::process::Command::new("/usr/bin/say").arg("testing one two three").spawn().expect("spawn say");
    let frames = collect(&rx, Duration::from_secs(4));
    cap.stop().expect("stop");
    cap.stop().expect("second stop is a no-op");
    let _ = say.wait();

    assert_frames_match(&frames, TrackKind::System, format);
    let total: usize = frames.iter().map(|f| f.samples.len() / format.1 as usize).sum();
    let peak = frames.iter().flat_map(|f| f.samples.iter()).fold(0f32, |m, s| m.max(s.abs()));
    eprintln!("system: {} callbacks, {total} frames, peak {peak}", frames.len());
    assert!(total > 48_000, "total frames {total}");
    assert!(peak > 0.01, "peak {peak}: tap delivered silence (permission?)");

    // Stopped means stopped: nothing arrives afterwards.
    let late = collect(&rx, Duration::from_millis(300));
    assert!(late.is_empty(), "{} frames after stop", late.len());
}

#[test]
#[ignore = "needs Microphone permission and an input device"]
fn mic_starts_on_default_device() {
    let bus = FrameBus::new();
    let rx = bus.subscribe(4096);
    let mut cap = MicCapture::new(None, false);
    let format = cap.format();
    cap.start(bus).expect("start mic");
    let frames = collect_after_first(&rx, Duration::from_secs(6), Duration::from_secs(1));
    cap.stop().expect("stop");
    assert_frames_match(&frames, TrackKind::Mic, format);
    let total: usize = frames.iter().map(|f| f.samples.len()).sum();
    eprintln!("mic: {} callbacks, {total} frames", frames.len());
    assert!(total > 0);
}

#[test]
#[ignore = "needs Microphone permission and an input device"]
fn mic_starts_with_voice_processing() {
    let bus = FrameBus::new();
    let rx = bus.subscribe(4096);
    let mut cap = MicCapture::new(None, true);
    let format = cap.format();
    cap.start(bus).expect("start mic with voice processing");
    let frames = collect_after_first(&rx, Duration::from_secs(6), Duration::from_secs(1));
    cap.stop().expect("stop");
    assert_frames_match(&frames, TrackKind::Mic, format);
    let total: usize = frames.iter().map(|f| f.samples.len()).sum();
    eprintln!("mic (voice processing): {} callbacks, {total} frames", frames.len());
    assert!(total > 0);
}

#[test]
fn mic_with_unknown_device_is_unavailable() {
    let mut cap = MicCapture::new(Some("tmee-test-no-such-device".into()), false);
    let err = cap.start(FrameBus::new()).expect_err("unknown device must fail");
    assert!(matches!(err, tmee_capture::source::CaptureError::DeviceUnavailable(_)), "{err:?}");
}
