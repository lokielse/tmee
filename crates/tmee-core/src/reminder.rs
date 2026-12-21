//! Meeting reminder policy: decides when to offer "Start recording" because a known meeting
//! app has started using the microphone. Pure: the caller supplies the apps currently using the
//! mic and the time, so it is testable without Core Audio.

use std::collections::HashMap;
use std::time::Duration;

/// Bundle IDs of meeting apps and browsers (Meet and other web calls) that trigger a reminder.
pub const DEFAULT_KNOWN: &[&str] = &[
    "com.microsoft.teams2",
    "com.microsoft.teams",
    "us.zoom.xos",
    "com.cisco.webexmeetingsapp",
    "com.google.Chrome",
    "com.apple.Safari",
    "com.microsoft.edgemac",
    "company.thebrowser.Browser",
    "com.apple.FaceTime",
];

/// How long an app must keep using the mic before the reminder fires.
pub const MIC_USE_BEFORE_FIRE: Duration = Duration::from_secs(3);
/// How long an app must stay off the mic before it can trigger a reminder again.
pub const QUIET_BEFORE_REARM: Duration = Duration::from_secs(60);

/// Display name of a known bundle ID; the bundle ID itself for anything else.
pub fn app_name(bundle_id: &str) -> String {
    match bundle_id {
        "com.microsoft.teams2" | "com.microsoft.teams" => "Microsoft Teams",
        "us.zoom.xos" => "Zoom",
        "com.cisco.webexmeetingsapp" => "Webex",
        "com.google.Chrome" => "Google Chrome",
        "com.apple.Safari" => "Safari",
        "com.microsoft.edgemac" => "Microsoft Edge",
        "company.thebrowser.Browser" => "Arc",
        "com.apple.FaceTime" => "FaceTime",
        other => other,
    }
    .to_owned()
}

#[derive(Debug, Clone, Copy)]
struct AppState {
    /// Start of the current uninterrupted mic use.
    using_since: Duration,
    /// Last time the app was seen using the mic.
    last_seen: Duration,
    /// Already reminded (or Tmee was recording) in this session.
    handled: bool,
}

#[derive(Debug, Clone)]
pub struct ReminderPolicy {
    known: Vec<String>,
    apps: HashMap<String, AppState>,
}

impl Default for ReminderPolicy {
    fn default() -> Self {
        Self::new(DEFAULT_KNOWN.iter().map(|s| s.to_string()).collect())
    }
}

impl ReminderPolicy {
    pub fn new(known: Vec<String>) -> Self {
        Self { known, apps: HashMap::new() }
    }

    /// The known bundle ID that `bundle_id` belongs to. Browsers and Electron apps use helper
    /// processes for the microphone (`com.google.Chrome.helper`), so a known ID also matches
    /// IDs below it: `bundle_id == known || bundle_id.starts_with(known + ".")`.
    fn known_for(&self, bundle_id: &str) -> Option<&str> {
        self.known
            .iter()
            .find(|k| bundle_id == k.as_str() || bundle_id.strip_prefix(k.as_str()).is_some_and(|rest| rest.starts_with('.')))
            .map(String::as_str)
    }

    /// Call every poll with the bundle IDs of processes using the mic. Returns the known bundle
    /// ID to remind about, at most once per session of mic use. A session ends when the app has
    /// been off the mic for 60 s. While Tmee records, current sessions count as handled, so the
    /// call being recorded does not trigger a reminder once recording stops.
    pub fn tick(&mut self, using_mic: &[String], recording: bool, now: Duration) -> Option<String> {
        let mut present: Vec<&str> = Vec::new();
        for id in using_mic {
            if let Some(k) = self.known_for(id)
                && !present.contains(&k)
            {
                present.push(k);
            }
        }
        let present: Vec<String> = present.into_iter().map(str::to_owned).collect();

        // Handled apps stay until they have been quiet for 60 s; an unhandled app that went
        // quiet has not used the mic continuously, so it starts over.
        self.apps.retain(|id, st| present.contains(id) || (st.handled && now.saturating_sub(st.last_seen) < QUIET_BEFORE_REARM));

        let mut fire = None;
        for id in &present {
            let st = self.apps.entry(id.clone()).or_insert(AppState { using_since: now, last_seen: now, handled: false });
            st.last_seen = now;
            if st.handled {
                continue;
            }
            if recording {
                st.handled = true;
            } else if fire.is_none() && now.saturating_sub(st.using_since) >= MIC_USE_BEFORE_FIRE {
                st.handled = true;
                fire = Some(id.clone());
            }
        }
        fire
    }
}
