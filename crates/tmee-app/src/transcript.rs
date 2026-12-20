//! The transcript the captions panel, the live view and the meeting page render. Pure: it is fed
//! live pipeline events (or the stored segments of a finished meeting) and knows nothing of the UI.
//!
//! Layout of `lines`: every final, sorted by `start_ms` (equal starts keep arrival order), then at
//! most one partial per track. A track's `Final` removes that track's partial.
//!
//! Status: `SttFailed` without a track means nothing is transcribed (`Failed`); a single track
//! failing only drops its partial, since the other track keeps listening.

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
    pub speaker: &'static str,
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

pub struct TranscriptModel {
    preset: AudioPreset,
    lines: Vec<Line>,
    /// `lines[..finals]` are finals, the rest partials.
    finals: usize,
    status: LiveStatus,
    translation_hint: Option<String>,
}

impl TranscriptModel {
    pub fn new(preset: AudioPreset) -> Self {
        TranscriptModel { preset, lines: Vec::new(), finals: 0, status: LiveStatus::Idle, translation_hint: None }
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
            speaker: live_speaker(s.track, self.preset),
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
            LiveEvent::Listening => self.set_status(LiveStatus::Listening),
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
                        speaker: live_speaker(*track, self.preset),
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
                // Translations follow their final closely: search from the newest line.
                let key = LineKey::Segment(id.clone());
                match self.lines[..self.finals].iter_mut().rev().find(|l| l.key == key) {
                    Some(l) => {
                        l.translation = Some(text.clone());
                        true
                    }
                    None => false,
                }
            }
            LiveEvent::SttFailed { track: Some(track), .. } => self.remove_partial(*track),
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
    pub fn translation_hint(&self) -> Option<&str> {
        self.translation_hint.as_deref()
    }
}
