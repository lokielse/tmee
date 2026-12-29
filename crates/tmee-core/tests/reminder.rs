use std::time::Duration;

use tmee_core::reminder::{ReminderPolicy, app_name, meeting_app};

fn s(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

const TEAMS: &str = "com.microsoft.teams2";

#[test]
fn fires_after_3s() {
    let mut p = ReminderPolicy::default();
    let using = ids(&[TEAMS]);
    assert_eq!(p.tick(&using, false, s(0)), None);
    assert_eq!(p.tick(&using, false, s(2)), None);
    assert_eq!(p.tick(&using, false, s(4)), Some(TEAMS.to_string()));
}

#[test]
fn fires_at_exactly_3s() {
    let mut p = ReminderPolicy::default();
    let using = ids(&[TEAMS]);
    assert_eq!(p.tick(&using, false, s(10)), None);
    assert_eq!(p.tick(&using, false, s(13)), Some(TEAMS.to_string()));
}

#[test]
fn does_not_fire_while_recording() {
    let mut p = ReminderPolicy::default();
    let using = ids(&[TEAMS]);
    for t in (0..20).step_by(2) {
        assert_eq!(p.tick(&using, true, s(t)), None, "t={t}");
    }
    // The call that was already being recorded does not remind after the recording stops.
    assert_eq!(p.tick(&using, false, s(22)), None);
}

#[test]
fn does_not_refire_same_session() {
    let mut p = ReminderPolicy::default();
    let using = ids(&[TEAMS]);
    p.tick(&using, false, s(0));
    assert!(p.tick(&using, false, s(4)).is_some());
    for t in (6..200).step_by(2) {
        assert_eq!(p.tick(&using, false, s(t)), None, "t={t}");
    }
    // A short gap (< 60 s) does not end the session either.
    assert_eq!(p.tick(&[], false, s(200)), None);
    assert_eq!(p.tick(&using, false, s(230)), None);
    assert_eq!(p.tick(&using, false, s(240)), None);
}

#[test]
fn refires_after_60s_gap() {
    let mut p = ReminderPolicy::default();
    let using = ids(&[TEAMS]);
    p.tick(&using, false, s(0));
    assert!(p.tick(&using, false, s(4)).is_some());
    assert_eq!(p.tick(&[], false, s(6)), None);
    assert_eq!(p.tick(&[], false, s(66)), None); // 62 s since the last use: the session is over
    assert_eq!(p.tick(&using, false, s(70)), None); // needs 3 s of use again
    assert_eq!(p.tick(&using, false, s(72)), None);
    assert_eq!(p.tick(&using, false, s(73)), Some(TEAMS.to_string()));
}

#[test]
fn use_must_be_continuous_for_3s() {
    let mut p = ReminderPolicy::default();
    let using = ids(&[TEAMS]);
    assert_eq!(p.tick(&using, false, s(0)), None);
    assert_eq!(p.tick(&using, false, s(2)), None);
    assert_eq!(p.tick(&[], false, s(4)), None);
    assert_eq!(p.tick(&using, false, s(6)), None); // restarted at 6 s
    assert_eq!(p.tick(&using, false, s(8)), None);
    assert_eq!(p.tick(&using, false, s(9)), Some(TEAMS.to_string()));
}

#[test]
fn ignores_unknown_apps() {
    let mut p = ReminderPolicy::default();
    let using = ids(&["com.example.Recorder", "com.google.Chromefoo"]);
    for t in (0..20).step_by(2) {
        assert_eq!(p.tick(&using, false, s(t)), None);
    }
}

#[test]
fn matches_helper_bundle_ids_by_prefix() {
    let mut p = ReminderPolicy::default();
    let using = ids(&["com.google.Chrome.helper"]);
    assert_eq!(p.tick(&using, false, s(0)), None);
    assert_eq!(p.tick(&using, false, s(4)), Some("com.google.Chrome".to_string()));
}

#[test]
fn apps_are_tracked_independently() {
    let mut p = ReminderPolicy::default();
    let teams = ids(&[TEAMS]);
    p.tick(&teams, false, s(0));
    assert!(p.tick(&teams, false, s(4)).is_some());
    let both = ids(&[TEAMS, "us.zoom.xos"]);
    assert_eq!(p.tick(&both, false, s(6)), None);
    assert_eq!(p.tick(&both, false, s(10)), Some("us.zoom.xos".to_string()));
}

#[test]
fn custom_known_list() {
    let mut p = ReminderPolicy::new(vec!["com.example.Meet".into()]);
    let using = ids(&["com.example.Meet", TEAMS]);
    p.tick(&using, false, s(0));
    assert_eq!(p.tick(&using, false, s(4)), Some("com.example.Meet".to_string()));
}

#[test]
fn app_names() {
    assert_eq!(app_name("com.microsoft.teams2"), "Microsoft Teams");
    assert_eq!(app_name("us.zoom.xos"), "Zoom");
    assert_eq!(app_name("com.google.Chrome"), "Google Chrome");
    assert_eq!(app_name("com.example.Other"), "com.example.Other");
}

#[test]
fn the_meeting_app_is_the_app_for_calls_that_uses_the_microphone() {
    assert_eq!(meeting_app(&ids(&["us.zoom.xos"])).as_deref(), Some("Zoom"));
    // Electron and WebView apps record from a helper process.
    assert_eq!(meeting_app(&ids(&["com.microsoft.teams2.helper"])).as_deref(), Some("Microsoft Teams"));
    assert_eq!(meeting_app(&ids(&["com.apple.VoiceMemos", "com.apple.FaceTime"])).as_deref(), Some("FaceTime"));
    // Not every app whose ID starts like a known one is that app.
    assert_eq!(meeting_app(&ids(&["us.zoom.xosmosis"])), None);
    assert_eq!(meeting_app(&ids(&["com.apple.VoiceMemos"])), None);
    assert_eq!(meeting_app(&[]), None);
}

#[test]
fn a_browser_does_not_say_which_call_is_in_it() {
    for browser in ["com.google.Chrome", "com.google.Chrome.helper", "com.apple.Safari", "com.microsoft.edgemac", "company.thebrowser.Browser"] {
        assert_eq!(meeting_app(&ids(&[browser])), None, "{browser}");
    }
    assert_eq!(meeting_app(&ids(&["com.google.Chrome.helper", "com.cisco.webexmeetingsapp"])).as_deref(), Some("Webex"));
}

#[test]
fn of_two_meeting_apps_the_one_that_is_known_first_is_named() {
    assert_eq!(meeting_app(&ids(&["us.zoom.xos", TEAMS])).as_deref(), Some("Microsoft Teams"));
    assert_eq!(meeting_app(&ids(&[TEAMS, "us.zoom.xos"])).as_deref(), Some("Microsoft Teams"));
}
