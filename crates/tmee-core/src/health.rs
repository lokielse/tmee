//! Recording health rules as a pure state machine.
//!
//! The owner feeds it what it sees (`observe`, `observe_disk`, `pause`, `resume`) and asks for the
//! warnings that are due (`poll`). Time is injected as a `Duration` on any monotonic origin (the
//! session uses time since the monitor started), so tests need no sleeps. Each warning is returned
//! once and returned again only after its condition has cleared in between.
//!
//! Rules:
//! - `NoFrames(t)`: an expected track delivered no frames for `no_frames_after`, counted from its
//!   last frame, or from the start (or the last resume) if it never delivered. Clears on a frame.
//! - `Silent(t)`: `t` stayed below `silence_rms` for `silence_after` while the other audio track had
//!   a block above it in the last `OTHER_ACTIVE_WINDOW`. A track with no frames is `NoFrames`, not
//!   silent.
//! - `DiskLow` below `disk_warn_bytes`, `DiskCritical` below `disk_stop_bytes` (replaces `DiskLow`).
//! - Disk warnings clear only above their threshold plus 256 MiB, so free space hovering at a
//!   threshold does not flap.
//! - While paused nothing about tracks is reported; `resume` restarts every track's timers.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tmee_model::TrackKind;

/// How recently the other track must have been above the silence level to call this one silent.
const OTHER_ACTIVE_WINDOW: Duration = Duration::from_secs(10);

/// A disk warning clears only once free space is this far above its threshold.
const DISK_HYSTERESIS: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct HealthConfig {
    pub no_frames_after: Duration,
    pub silence_after: Duration,
    pub silence_rms: f32,
    pub disk_warn_bytes: u64,
    pub disk_stop_bytes: u64,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            no_frames_after: Duration::from_secs(5),
            silence_after: Duration::from_secs(120),
            silence_rms: 0.001,
            disk_warn_bytes: 2_000_000_000,
            disk_stop_bytes: 500_000_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HealthWarning {
    /// The track delivers no frames (never did, or stopped): check the permission or the device.
    NoFrames(TrackKind),
    /// The track has been silent for a long time while the other one is active.
    Silent(TrackKind),
    DiskLow { free_bytes: u64 },
    /// Recording must stop now to keep the files intact.
    DiskCritical { free_bytes: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    NoFrames(TrackKind),
    Silent(TrackKind),
    DiskLow,
    DiskCritical,
}

#[derive(Debug, Clone, Copy)]
struct Track {
    /// Where the no-frames timer counts from when no frame was seen yet.
    since: Duration,
    last_frame: Option<Duration>,
    /// Start of the current run of below-threshold blocks.
    quiet_since: Option<Duration>,
    last_loud: Option<Duration>,
}

impl Track {
    fn new(now: Duration) -> Self {
        Self { since: now, last_frame: None, quiet_since: None, last_loud: None }
    }
}

pub struct HealthMonitor {
    cfg: HealthConfig,
    tracks: HashMap<TrackKind, Track>,
    disk_free: Option<u64>,
    paused: bool,
    active: HashSet<Key>,
}

impl HealthMonitor {
    pub fn new(cfg: HealthConfig) -> Self {
        Self { cfg, tracks: HashMap::new(), disk_free: None, paused: false, active: HashSet::new() }
    }

    /// Declares an audio track that should deliver frames, starting its timers at `now`.
    pub fn expect(&mut self, track: TrackKind, now: Duration) {
        self.tracks.insert(track, Track::new(now));
    }

    /// One block of audio: its RMS and the number of frames (0 means nothing was delivered).
    /// Ignored while paused and for tracks that were not `expect`ed.
    pub fn observe(&mut self, track: TrackKind, rms: f32, frames: u64, now: Duration) {
        if self.paused || frames == 0 {
            return;
        }
        let silence_rms = self.cfg.silence_rms;
        let Some(t) = self.tracks.get_mut(&track) else { return };
        t.last_frame = Some(now);
        if rms >= silence_rms {
            t.quiet_since = None;
            t.last_loud = Some(now);
        } else if t.quiet_since.is_none() {
            t.quiet_since = Some(now);
        }
    }

    pub fn observe_disk(&mut self, free_bytes: u64, _now: Duration) {
        self.disk_free = Some(free_bytes);
    }

    pub fn pause(&mut self, _now: Duration) {
        self.paused = true;
    }

    /// Restarts every track's timers and clears track warnings, so pause gaps never count.
    pub fn resume(&mut self, now: Duration) {
        if !self.paused {
            return;
        }
        self.paused = false;
        for t in self.tracks.values_mut() {
            *t = Track::new(now);
        }
        self.active.retain(|k| matches!(k, Key::DiskLow | Key::DiskCritical));
    }

    /// Warnings that became due since the last poll, in a stable order
    /// (no frames, silent, disk; tracks in `TrackKind` name order).
    pub fn poll(&mut self, now: Duration) -> Vec<HealthWarning> {
        let mut due: Vec<(Key, HealthWarning)> = Vec::new();
        if !self.paused {
            let mut kinds: Vec<_> = self.tracks.keys().copied().collect();
            kinds.sort_by_key(|k| k.as_str());
            for &k in &kinds {
                if self.stalled(k, now) {
                    due.push((Key::NoFrames(k), HealthWarning::NoFrames(k)));
                }
            }
            for &k in &kinds {
                // Once warned, it stays active until the track itself gets loud or stops delivering,
                // so the other track's pauses never make it fire again.
                let was = self.active.contains(&Key::Silent(k));
                let silent = if was {
                    self.tracks.get(&k).is_some_and(|t| t.quiet_since.is_some()) && !self.stalled(k, now)
                } else {
                    self.silent(k, now)
                };
                if silent {
                    due.push((Key::Silent(k), HealthWarning::Silent(k)));
                }
            }
        }
        if let Some(free) = self.disk_free {
            let was_critical = self.active.contains(&Key::DiskCritical);
            let was_low = was_critical || self.active.contains(&Key::DiskLow);
            let critical = free < self.cfg.disk_stop_bytes || (was_critical && free < self.cfg.disk_stop_bytes + DISK_HYSTERESIS);
            let low = free < self.cfg.disk_warn_bytes || (was_low && free < self.cfg.disk_warn_bytes + DISK_HYSTERESIS);
            if critical {
                due.push((Key::DiskCritical, HealthWarning::DiskCritical { free_bytes: free }));
            } else if low {
                due.push((Key::DiskLow, HealthWarning::DiskLow { free_bytes: free }));
            }
        }
        let current: HashSet<Key> = due.iter().map(|(k, _)| *k).collect();
        let out = due.into_iter().filter(|(k, _)| !self.active.contains(k)).map(|(_, w)| w).collect();
        self.active = current;
        out
    }

    fn stalled(&self, track: TrackKind, now: Duration) -> bool {
        self.tracks.get(&track).is_some_and(|t| {
            let from = t.last_frame.unwrap_or(t.since);
            now.saturating_sub(from) >= self.cfg.no_frames_after
        })
    }

    fn silent(&self, track: TrackKind, now: Duration) -> bool {
        let Some(t) = self.tracks.get(&track) else { return false };
        let Some(quiet_since) = t.quiet_since else { return false };
        if self.stalled(track, now) || now.saturating_sub(quiet_since) < self.cfg.silence_after {
            return false;
        }
        self.tracks.iter().any(|(k, o)| {
            *k != track && !self.stalled(*k, now) && o.last_loud.is_some_and(|l| now.saturating_sub(l) <= OTHER_ACTIVE_WINDOW)
        })
    }
}
