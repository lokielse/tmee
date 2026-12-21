use std::time::Duration;

use tmee_core::health::{HealthConfig, HealthMonitor, HealthWarning};
use tmee_model::TrackKind::{Mic, System};

const GB: u64 = 1_000_000_000;
const LOUD: f32 = 0.1;
/// Below the silence level but not digital silence (a real, quiet signal).
const QUIET: f32 = 0.0001;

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
    assert_eq!(c.blocked_after, secs(10));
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
        m.observe(System, QUIET, 480, secs(s));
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
    m.observe(System, QUIET, 480, secs(122));
    assert!(m.poll(secs(122)).is_empty(), "not repeated");
    // The system track speaks: the warning clears.
    m.observe(Mic, LOUD, 480, secs(123));
    m.observe(System, LOUD, 480, secs(123));
    assert!(m.poll(secs(123)).is_empty());
}

#[test]
fn silent_fires_once_despite_other_track_pauses() {
    let mut m = monitor();
    let mut fired = 0;
    for t in 0..=160u64 {
        let mic = if (131..=145).contains(&t) { 0.0 } else { LOUD };
        m.observe(Mic, mic, 480, secs(t));
        m.observe(System, QUIET, 480, secs(t));
        fired += m.poll(secs(t)).iter().filter(|w| **w == HealthWarning::Silent(System)).count();
    }
    assert_eq!(fired, 1);
}

#[test]
fn disk_thresholds() {
    let mut m = monitor();
    let tick = |m: &mut HealthMonitor, t: u64, free: u64| {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, LOUD, 480, secs(t));
        m.observe_disk(free, secs(t));
        m.poll(secs(t))
    };
    assert!(tick(&mut m, 0, 3 * GB).is_empty());
    assert_eq!(tick(&mut m, 10, 1_500_000_000), vec![HealthWarning::DiskLow { free_bytes: 1_500_000_000 }]);
    assert!(tick(&mut m, 11, 1_500_000_000).is_empty());
    assert_eq!(tick(&mut m, 20, 400_000_000), vec![HealthWarning::DiskCritical { free_bytes: 400_000_000 }]);
    assert!(tick(&mut m, 21, 400_000_000).is_empty());
}

#[test]
fn disk_warnings_do_not_flap_at_a_threshold() {
    let mut m = monitor();
    let tick = |m: &mut HealthMonitor, t: u64, free: u64| {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, LOUD, 480, secs(t));
        m.observe_disk(free, secs(t));
        m.poll(secs(t))
    };
    assert_eq!(tick(&mut m, 0, 1_900_000_000).len(), 1);
    // Hovering just above the warn threshold: still the same warning, no repeat.
    for (i, free) in [2_050_000_000u64, 1_990_000_000, 2_100_000_000, 1_950_000_000].into_iter().enumerate() {
        assert!(tick(&mut m, 10 * (i as u64 + 1), free).is_empty(), "free={free}");
    }
    // Clearly above: clears, and a later drop warns again.
    assert!(tick(&mut m, 100, 3 * GB).is_empty());
    assert_eq!(tick(&mut m, 110, 1_900_000_000).len(), 1);
    // Same around the critical threshold.
    assert_eq!(tick(&mut m, 120, 490_000_000), vec![HealthWarning::DiskCritical { free_bytes: 490_000_000 }]);
    assert!(tick(&mut m, 130, 600_000_000).is_empty());
    assert!(tick(&mut m, 140, 480_000_000).is_empty());
}

#[test]
fn system_digital_silence_while_mic_is_active_means_blocked_after_10s() {
    let mut m = monitor();
    for t in 0..=12u64 {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, 0.0, 480, secs(t));
        let w = m.poll(secs(t));
        match t {
            10 => assert_eq!(w, vec![HealthWarning::SystemAudioBlocked], "t={t}"),
            _ => assert!(w.is_empty(), "t={t}: {w:?}"),
        }
    }
    // Stays reported (no repeat, and no Silent on top of it) while the zeros go on.
    for t in 13..=200u64 {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, 0.0, 480, secs(t));
        assert!(m.poll(secs(t)).is_empty(), "t={t}");
    }
}

#[test]
fn blocked_counts_from_when_the_mic_got_active() {
    let mut m = monitor();
    for t in 0..=30u64 {
        let mic = if t < 15 { QUIET } else { LOUD };
        m.observe(Mic, mic, 480, secs(t));
        m.observe(System, 0.0, 480, secs(t));
        let w = m.poll(secs(t));
        if t == 25 {
            assert_eq!(w, vec![HealthWarning::SystemAudioBlocked]);
        } else {
            assert!(w.is_empty(), "t={t}: {w:?}");
        }
    }
}

#[test]
fn any_nonzero_system_sample_rules_out_blocked() {
    let mut m = monitor();
    m.observe(System, QUIET, 480, Duration::ZERO); // real (quiet) audio once
    for t in 1..=60u64 {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, 0.0, 480, secs(t));
        assert!(m.poll(secs(t)).is_empty(), "t={t}");
    }
}

#[test]
fn blocked_clears_when_system_audio_arrives() {
    let mut m = monitor();
    for t in 0..=10u64 {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, 0.0, 480, secs(t));
        m.poll(secs(t));
    }
    m.observe(Mic, LOUD, 480, secs(11));
    m.observe(System, LOUD, 480, secs(11));
    assert!(m.poll(secs(11)).is_empty());
    // Zeros again afterwards are ordinary silence (the permission works), not blocked.
    for t in 12..=40u64 {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, 0.0, 480, secs(t));
        assert!(m.poll(secs(t)).is_empty(), "t={t}");
    }
}

#[test]
fn mic_digital_silence_is_not_blocked() {
    let mut m = monitor();
    for t in 0..=60u64 {
        m.observe(Mic, 0.0, 480, secs(t));
        m.observe(System, LOUD, 480, secs(t));
        assert!(m.poll(secs(t)).is_empty(), "t={t}");
    }
}

#[test]
fn writer_failure_and_drops_are_reported_once_even_across_pauses() {
    let mut m = monitor();
    let tick = |m: &mut HealthMonitor, t: u64| {
        m.observe(Mic, LOUD, 480, secs(t));
        m.observe(System, LOUD, 480, secs(t));
        m.poll(secs(t))
    };
    m.observe_writer(Mic, false, 0);
    m.observe_writer(System, false, 0);
    assert!(tick(&mut m, 0).is_empty());
    m.observe_writer(System, false, 3);
    assert_eq!(tick(&mut m, 1), vec![HealthWarning::FramesDropped(System)]);
    m.observe_writer(System, false, 9);
    assert!(tick(&mut m, 2).is_empty(), "drops are reported once");
    m.observe_writer(Mic, true, 0);
    assert_eq!(tick(&mut m, 3), vec![HealthWarning::TrackWriteFailed(Mic)]);
    assert!(tick(&mut m, 4).is_empty());
    m.pause(secs(5));
    assert!(m.poll(secs(6)).is_empty());
    m.resume(secs(7));
    assert!(tick(&mut m, 8).is_empty(), "not repeated after a pause");
}
