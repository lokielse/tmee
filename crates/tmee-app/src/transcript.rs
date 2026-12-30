//! The transcript the captions panel, the live view and the meeting page render. Pure: it is fed
//! live pipeline events (or the stored segments of a finished meeting) and knows nothing of the UI.
//!
//! Layout of `lines`: every final, sorted by `start_ms` (equal starts keep arrival order), then at
//! most one partial per track. A track's `Final` removes that track's partial.
//!
//! Status: `SttFailed` without a track, or for every track of the preset, means nothing is
//! transcribed (`Failed`, for good). While another track keeps listening, a failed one only drops
//! its partial.

use tmee_core::live::LiveEvent;
use tmee_model::live::{Segment, SegmentId, live_speaker};
use tmee_model::{AudioPreset, TrackKind};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LineKey {
    Segment(SegmentId),
    Partial(TrackKind),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub key: LineKey,
    pub track: TrackKind,
    pub speaker: String,
    /// Media timeline milliseconds.
    pub start_ms: i64,
    pub text: String,
    pub translation: Option<String>,
    /// Volatile text that may still change.
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveStatus {
    Idle,
    /// Speech assets are being installed.
    Preparing,
    Listening,
    Failed(String),
}

/// Why translation is not shown, and where that is fixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationHint {
    pub text: String,
    /// A provider translates, so Tmee's settings fix it; else those of macOS do (a language to
    /// download).
    pub by_provider: bool,
}

pub struct TranscriptModel {
    preset: AudioPreset,
    lines: Vec<Line>,
    /// `lines[..finals]` are finals, the rest partials.
    finals: usize,
    status: LiveStatus,
    failed_tracks: Vec<TrackKind>,
    translation_hint: Option<String>,
    translated_by_provider: bool,
}

impl TranscriptModel {
    pub fn new(preset: AudioPreset) -> Self {
        TranscriptModel { preset, lines: Vec::new(), finals: 0, status: LiveStatus::Idle, failed_tracks: Vec::new(), translation_hint: None, translated_by_provider: false }
    }

    /// A provider translates this recording instead of macOS.
    pub fn translated_by_provider(mut self, yes: bool) -> Self {
        self.translated_by_provider = yes;
        self
    }

    /// The stored transcript of a meeting.
    pub fn from_segments(segs: &[Segment], preset: AudioPreset) -> Self {
        let mut m = Self::new(preset);
        m.lines = segs.iter().map(|s| m.final_line(s)).collect();
        m.lines.sort_by_key(|l| l.start_ms); // stable
        m.finals = m.lines.len();
        m
    }

    fn final_line(&self, s: &Segment) -> Line {
        Line {
            key: LineKey::Segment(s.id.clone()),
            track: s.track,
            speaker: s.speaker_label(self.preset).into(),
            start_ms: s.start_ms,
            text: s.text.clone(),
            translation: s.translation.clone(),
            partial: false,
        }
    }

    fn partial_index(&self, track: TrackKind) -> Option<usize> {
        self.lines[self.finals..].iter().position(|l| l.track == track).map(|i| self.finals + i)
    }

    fn remove_partial(&mut self, track: TrackKind) -> bool {
        match self.partial_index(track) {
            Some(i) => {
                self.lines.remove(i);
                true
            }
            None => false,
        }
    }

    /// Applies a pipeline event; `true` when anything shown changed.
    pub fn apply(&mut self, ev: &LiveEvent) -> bool {
        match ev {
            LiveEvent::Preparing => self.set_status(LiveStatus::Preparing),
            // A track may fail before the pipeline says that it listens.
            LiveEvent::Listening if matches!(self.status, LiveStatus::Failed(_)) => false,
            LiveEvent::Listening => self.set_status(LiveStatus::Listening),
            // Nothing is being said, or what was heard was nothing after all.
            LiveEvent::Partial { track, text, .. } if text.trim().is_empty() => self.remove_partial(*track),
            LiveEvent::Partial { track, text, start_ms } => {
                if let Some(i) = self.partial_index(*track) {
                    let l = &mut self.lines[i];
                    if l.text == *text && l.start_ms == *start_ms {
                        return false;
                    }
                    l.text.clone_from(text);
                    l.start_ms = *start_ms;
                } else {
                    self.lines.push(Line {
                        key: LineKey::Partial(*track),
                        track: *track,
                        speaker: live_speaker(*track, self.preset).into(),
                        start_ms: *start_ms,
                        text: text.clone(),
                        translation: None,
                        partial: true,
                    });
                }
                true
            }
            LiveEvent::Final(s) => {
                self.remove_partial(s.track);
                let at = self.lines[..self.finals].partition_point(|l| l.start_ms <= s.start_ms);
                let line = self.final_line(s);
                self.lines.insert(at, line);
                self.finals += 1;
                true
            }
            LiveEvent::Translated { id, text } => {
                // It works (again).
                let hinted = self.translation_hint.take().is_some();
                // Translations follow their final closely: search from the newest line.
                let key = LineKey::Segment(id.clone());
                match self.lines[..self.finals].iter_mut().rev().find(|l| l.key == key) {
                    Some(l) => {
                        l.translation = Some(text.clone());
                        true
                    }
                    None => hinted,
                }
            }
            LiveEvent::Echo { id: None } => self.remove_partial(TrackKind::Mic),
            LiveEvent::Echo { id: Some(id) } => {
                let key = LineKey::Segment(id.clone());
                match self.lines[..self.finals].iter().rposition(|l| l.key == key) {
                    Some(i) => {
                        self.lines.remove(i);
                        self.finals -= 1;
                        true
                    }
                    None => false,
                }
            }
            LiveEvent::SttFailed { track: Some(track), reason } => {
                if !self.failed_tracks.contains(track) {
                    self.failed_tracks.push(*track);
                }
                let removed = self.remove_partial(*track);
                let expected: &[TrackKind] = match self.preset {
                    AudioPreset::SystemAndMic => &[TrackKind::System, TrackKind::Mic],
                    AudioPreset::MicOnly => &[TrackKind::Mic],
                };
                let all = expected.iter().all(|t| self.failed_tracks.contains(t));
                (all && self.set_status(LiveStatus::Failed(reason.clone()))) || removed
            }
            LiveEvent::SttFailed { track: None, reason } => {
                self.lines.truncate(self.finals);
                self.set_status(LiveStatus::Failed(reason.clone()))
            }
            LiveEvent::TranslationUnavailable(msg) => {
                self.translation_hint = Some(msg.clone());
                true
            }
            LiveEvent::Saved => false,
        }
    }

    fn set_status(&mut self, s: LiveStatus) -> bool {
        let changed = self.status != s;
        self.status = s;
        changed
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Index of the last final line starting at or before `media_ms`.
    pub fn line_at(&self, media_ms: i64) -> Option<usize> {
        self.lines[..self.finals].partition_point(|l| l.start_ms <= media_ms).checked_sub(1)
    }

    pub fn status(&self) -> LiveStatus {
        self.status.clone()
    }

    /// Why translation is not shown (e.g. where to download the language), once reported.
    pub fn translation_hint(&self) -> Option<TranslationHint> {
        self.translation_hint.clone().map(|text| TranslationHint { text, by_provider: self.translated_by_provider })
    }
}
