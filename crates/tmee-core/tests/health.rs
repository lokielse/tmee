use std::time::Duration;

use tmee_core::health::{HealthConfig, HealthMonitor, HealthWarning};
use tmee_model::TrackKind::{Mic, System};

const GB: u64 = 1_000_000_000;
const LOUD: f32 = 0.1;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn ms(s: u64) -> Duration {
    Duration::from_millis(s)
}

fn monitor() -> HealthMonitor {
    let mut m = HealthMonitor::new(HealthConfig::default());
    m.expect(Mic, Duration::ZERO);
    m.expect(System, Duration::ZERO);
    m
}

#[test]
fn defaults_match_the_spec() {
    let c = HealthConfig::default();
    assert_eq!(c.no_frames_after, secs(5));
    assert_eq!(c.silence_after, secs(120));
    assert_eq!(c.silence_rms, 0.001);
    assert_eq!(c.disk_warn_bytes, 2 * GB);
    assert_eq!(c.disk_stop_bytes, 500_000_000);
}

#[test]
fn no_frames_on_system_after_5s() {
    let mut m = monitor();
    let mut t = 0;
    while t < 4_900 {
        m.observe(Mic, LOUD, 480, ms(t));
        assert!(m.poll(ms(t)).is_empty(), "t={t}");
        t += 100;
    }
    m.observe(Mic, LOUD, 480, ms(5_000));
    assert_eq!(m.poll(secs(5)), vec![HealthWarning::NoFrames(System)]);
    m.observe(Mic, LOUD, 480, ms(6_000));
    assert!(m.poll(secs(6)).is_empty(), "not repeated");
}

#[test]
fn no_frames_after_stall() {
    let mut m = monitor();
    for s in 0..=10 {
        m.observe(Mic, LOUD, 480, secs(s));
        m.observe(System, LOUD, 480, secs(s));
        assert!(m.poll(secs(s)).is_empty());
    }
    // System stalls after t=10 s; the mic keeps going.
    for s in 11..=14 {
        m.observe(Mic, LOUD, 480, secs(s));
        assert!(m.poll(secs(s)).is_empty(), "t={s}");
    }
    m.observe(Mic, LOUD, 480, secs(15));
    assert_eq!(m.poll(secs(15)), vec![HealthWarning::NoFrames(System)]);
    m.observe(Mic, LOUD, 480, secs(16));
    assert!(m.poll(secs(16)).is_empty(), "not repeated while stalled");
    // Frames resume: the warning clears.
    m.observe(System, LOUD, 480, secs(20));
    m.observe(Mic, LOUD, 480, secs(20));
    assert!(m.poll(secs(20)).is_empty());
    // And can fire again on a later stall.
    m.observe(Mic, LOUD, 480, secs(24));
    assert!(m.poll(secs(24)).is_empty());
    m.observe(Mic, LOUD, 480, secs(25));
    assert_eq!(m.poll(secs(25)), vec![HealthWarning::NoFrames(System)]);
}

#[test]
fn zero_frame_observation_is_not_delivery() {
    let mut m = monitor();
    m.observe(Mic, LOUD, 480, Duration::ZERO);
    m.observe(System, 0.0, 0, Duration::ZERO);
    m.observe(Mic, LOUD, 480, secs(5));
    assert_eq!(m.poll(secs(5)), vec![HealthWarning::NoFrames(System)]);
}

#[test]
fn paused_sessions_do_not_warn_and_resume_resets_timers() {
    let mut m = monitor();
    m.observe(Mic, LOUD, 480, Duration::ZERO);
    m.observe(System, LOUD, 480, Duration::ZERO);
    m.pause(secs(1));
    assert!(m.poll(secs(60)).is_empty());
    assert!(m.poll(secs(500)).is_empty());
    m.resume(secs(500));
    assert!(m.poll(ms(504_900)).is_empty());
    assert_eq!(m.poll(secs(505)), vec![HealthWarning::NoFrames(Mic), HealthWarning::NoFrames(System)]);
}

#[test]
fn silence_only_when_other_track_active() {
    let mut m = monitor();
    for s in 0..=200 {
        m.observe(Mic, 0.0, 480, secs(s));
        m.observe(System, 0.0, 480, secs(s));
        assert!(m.poll(secs(s)).is_empty(), "t={s}");
    }

    let mut m = monitor();
    for s in 0..=121 { // warns once, at 120 s
        m.observe(Mic, LOUD, 480, secs(s));
        m.observe(System, 0.0, 480, secs(s));
        let w = m.poll(secs(s));
        if s < 120 {
            assert!(w.is_empty(), "t={s}");
        }
        if s == 120 {
            assert_eq!(w, vec![HealthWarning::Silent(System)]);
        }
        if s == 121 {
            assert!(w.is_empty(), "not repeated");
        }
    }
    m.observe(Mic, LOUD, 480, secs(122));
    m.observe(System, 0.0, 480, secs(122));
    assert!(m.poll(secs(122)).is_empty(), "not repeated");
    // The system track speaks: the warning clears.
    m.observe(Mic, LOUD, 480, secs(123));
    m.observe(System, LOUD, 480, secs(123));
    assert!(m.poll(secs(123)).is_empty());
}

#[test]
fn disk_thresholds() {
    let mut m = monitor();
    m.observe_disk(3 * GB, Duration::ZERO);
    assert!(m.poll(Duration::ZERO).is_empty());
    m.observe_disk(1_500_000_000, secs(10));
    m.observe(Mic, LOUD, 480, secs(1));
    m.observe(System, LOUD, 480, secs(1));
    assert_eq!(m.poll(secs(1)), vec![HealthWarning::DiskLow { free_bytes: 1_500_000_000 }]);
    assert!(m.poll(secs(2)).is_empty());
    m.observe_disk(400_000_000, secs(20));
    assert_eq!(m.poll(secs(2)), vec![HealthWarning::DiskCritical { free_bytes: 400_000_000 }]);
    assert!(m.poll(secs(3)).is_empty());
}
