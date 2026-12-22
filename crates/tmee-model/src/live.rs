//! Vocabulary of live transcription: segments, engine traits and small rules.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{AudioPreset, MeetingId, TrackKind};

uuid_id!(SegmentId);

/// The cluster is local to this meeting. Names never serve as identifiers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Speaker {
    pub cluster: i64,
    pub name: String,
}

impl Segment {
    pub fn speaker_label(&self, preset: AudioPreset) -> &str {
        self.speaker.as_ref().map_or_else(|| live_speaker(self.track, preset), |s| &s.name)
    }
}

/// One transcribed sentence. Times are milliseconds on the media timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<Speaker>,
    pub id: SegmentId,
    pub meeting: MeetingId,
    pub track: TrackKind,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub translation: Option<String>,
}

/// A speech engine result. Times are seconds from the start of that stream's (or file's) audio.
#[derive(Debug, Clone, PartialEq)]
pub struct SttUpdate {
    pub is_final: bool,
    pub text: String,
    pub start_s: f64,
    pub end_s: f64,
}

pub trait SttEngine: Send + Sync {
    /// Blocks until the locale's assets are installed.
    fn prepare(&self, locale: &str, progress: &mut dyn FnMut(f64)) -> Result<(), String>;
    fn start(&self, locale: &str, sample_rate: u32, channels: u16) -> Result<Box<dyn SttStream>, String>;
    /// Returns finals only.
    fn transcribe_file(&self, path: &Path, locale: &str) -> Result<Vec<SttUpdate>, String>;
}

pub trait SttStream: Send {
    fn push(&mut self, interleaved: &[f32]);
    fn updates(&self) -> crossbeam_channel::Receiver<SttUpdate>;
    /// Blocks until every remaining final was sent on `updates` (at most 10 s).
    fn finish(self: Box<Self>) -> Result<(), String>;
}

pub trait Translator: Send + Sync {
    fn translate(&self, text: &str) -> Result<String, String>;

    /// After a failed `translate`: `true` when every later call will fail too (the translator could
    /// not be created, or its service hung), `false` when only that text failed.
    fn is_unavailable(&self) -> bool {
        false
    }
}

/// Live speaker label (spec §5.2).
pub fn live_speaker(track: TrackKind, preset: AudioPreset) -> &'static str {
    match (track, preset) {
        (TrackKind::Mic, AudioPreset::MicOnly) => "Room",
        (TrackKind::Mic, AudioPreset::SystemAndMic) => "Me",
        _ => "Others",
    }
}

/// "0:01", "10:02", "1:02:03" on the media timeline.
pub fn timestamp(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    let (h, m, s) = (s / 3600, s % 3600 / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn primary_subtag(lang: &str) -> String {
    lang.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase()
}

/// Translation is needed only when the primary language subtags differ.
pub fn needs_translation(meeting_lang: &str, user_lang: &str) -> bool {
    primary_subtag(meeting_lang) != primary_subtag(user_lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_follows_primary_subtag() {
        assert!(!needs_translation("en-US", "en-GB"));
        assert!(needs_translation("en-US", "zh-Hans"));
        assert!(!needs_translation("zh-CN", "zh-Hans"));
    }

    #[test]
    fn speaker_labels() {
        assert_eq!(live_speaker(TrackKind::Mic, AudioPreset::MicOnly), "Room");
        assert_eq!(live_speaker(TrackKind::Mic, AudioPreset::SystemAndMic), "Me");
        assert_eq!(live_speaker(TrackKind::System, AudioPreset::SystemAndMic), "Others");
    }
}
