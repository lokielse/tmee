//! Transcript line rendering shared by the captions panel, the live view and the meeting page:
//! which lines the captions show, which text of a line is primary, and the speaker colors
//! (spec §5.6 visual tokens).

use crate::transcript::{Line, TranscriptModel};

/// The captions' lines: the last `max_turns` finals, then every partial (oldest first).
pub fn caption_lines(model: &TranscriptModel, max_turns: usize) -> Vec<&Line> {
    let lines = model.lines();
    // Partials always follow every final.
    let finals = lines.iter().rposition(|l| !l.partial).map_or(0, |i| i + 1);
    lines[finals.saturating_sub(max_turns)..].iter().collect()
}

/// What a line shows, in the bilingual hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineText<'a> {
    /// A translated final: the translation is primary, the original secondary.
    Bilingual { primary: &'a str, secondary: &'a str },
    /// A final without translation: the original in the primary style.
    Original(&'a str),
    /// Volatile text: the original in the secondary size, faded (`LineStyle::partial_color`).
    Partial(&'a str),
}

pub fn line_text(line: &Line) -> LineText<'_> {
    match (&line.translation, line.partial) {
        (_, true) => LineText::Partial(&line.text),
        (Some(t), false) => LineText::Bilingual { primary: t, secondary: &line.text },
        (None, false) => LineText::Original(&line.text),
    }
}

/// A live speaker's color as `0xRRGGBB`: Me orange, Room purple, anyone else (Others) cyan.
pub fn speaker_rgb(speaker: &str) -> u32 {
    match speaker {
        "Me" => 0xFF9F0A,
        "Room" => 0xBF5AF2,
        _ => 0x64D2FF,
    }
}

#[cfg(target_os = "macos")]
pub use render::*;

#[cfg(target_os = "macos")]
mod render {
    use gpui_kit::component::theme::Colorize as _;
    use gpui_kit::*;

    use super::{LineText, line_text, speaker_rgb};
    use crate::transcript::{Line, LineKey, TranscriptModel};

    /// Rows re-measured after a change: the last finals (a final can sort in among them and
    /// translations arrive for recent lines) and every partial.
    const REMEASURE_TAIL: usize = 8;

    /// Keeps a virtualized `list` in step with a `TranscriptModel`, re-measuring only the tail so
    /// the scroll position survives updates.
    pub struct ListSync {
        pub list: ListState,
        /// The model's line and final counts and first line the list was last told about.
        len: usize,
        finals: usize,
        first: Option<LineKey>,
    }

    impl ListSync {
        pub fn new(list: ListState) -> Self {
            ListSync { list, len: 0, finals: 0, first: None }
        }

        /// Line count, final count and the first line's key.
        fn counts(model: &TranscriptModel) -> (usize, usize, Option<LineKey>) {
            let lines = model.lines();
            (lines.len(), lines.iter().rposition(|l| !l.partial).map_or(0, |i| i + 1), lines.first().map(|l| l.key.clone()))
        }

        /// Forgets every measured row (the list's scroll position too).
        pub fn reset(&mut self, model: &TranscriptModel) {
            (self.len, self.finals, self.first) = Self::counts(model);
            self.list.reset(self.len);
        }

        /// After a model change: re-measures the tail, or everything when the transcript was
        /// replaced. Returns `true` when it reset.
        pub fn update(&mut self, model: &TranscriptModel) -> bool {
            let (len, finals, first) = Self::counts(model);
            if finals < self.finals || (self.finals > 0 && first != self.first) {
                // The transcript was replaced in place (or a line sorted in before the first):
                // older rows' measured heights no longer match, so start over.
                self.reset(model);
                return true;
            }
            let start = self.finals.saturating_sub(REMEASURE_TAIL);
            self.list.splice(start..self.len, len - start);
            (self.len, self.finals, self.first) = (len, finals, first);
            false
        }
    }

    /// The speaker color for a dot; `speaker_text_color` for text.
    pub fn speaker_color(speaker: &str) -> Hsla {
        rgb(speaker_rgb(speaker)).into()
    }

    /// Speaker text color: the token as is on dark backgrounds, darkened on light ones.
    pub fn speaker_text_color(speaker: &str, dark: bool) -> Hsla {
        let c = speaker_color(speaker);
        if dark { c } else { c.darken(0.25) }
    }

    /// Sizes and colors of one surface's lines (captions, main window, meeting page).
    #[derive(Debug, Clone, Copy)]
    pub struct LineStyle {
        pub primary_size: Pixels,
        pub primary_weight: FontWeight,
        pub primary_color: Hsla,
        pub secondary_size: Pixels,
        pub secondary_color: Hsla,
        /// Partial (volatile) text, in the secondary size: captions white at 42%, windows the
        /// secondary color at 60% of its opacity.
        pub partial_color: Hsla,
        /// The surface is dark (speaker colors are used as is).
        pub dark: bool,
    }

    /// The speaker label: a 6 px dot and the name, 11 px semibold, in the speaker color.
    pub fn speaker_label(line: &Line, dark: bool) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .mb(px(2.0))
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(speaker_text_color(line.speaker, dark))
            .child(div().flex_none().size(px(6.0)).rounded_full().bg(speaker_color(line.speaker)))
            .child(line.speaker)
    }

    /// The line's text in the bilingual hierarchy (without the speaker label).
    pub fn line_body(line: &Line, style: &LineStyle) -> Div {
        let primary = |t: &str| {
            div()
                .text_size(style.primary_size)
                .font_weight(style.primary_weight)
                .line_height(relative(1.35))
                .text_color(style.primary_color)
                .child(t.to_owned())
        };
        let secondary = |t: &str| {
            div().text_size(style.secondary_size).line_height(relative(1.4)).text_color(style.secondary_color).child(t.to_owned())
        };
        let body = div().flex().flex_col();
        match line_text(line) {
            LineText::Bilingual { primary: p, secondary: s } => body.child(primary(p)).child(secondary(s).mt(px(1.0))),
            LineText::Original(t) => body.child(primary(t)),
            LineText::Partial(t) => body.child(secondary(t).text_color(style.partial_color)),
        }
    }

    /// Speaker label above the line's text.
    pub fn line_turn(line: &Line, style: &LineStyle) -> Div {
        div().flex().flex_col().child(speaker_label(line, style.dark)).child(line_body(line, style))
    }
}

#[cfg(test)]
mod tests {
    use tmee_core::live::LiveEvent;
    use tmee_model::live::{Segment, SegmentId};
    use tmee_model::{AudioPreset, MeetingId, TrackKind};

    use super::*;
    use crate::transcript::TranscriptModel;

    fn fin(track: TrackKind, start_ms: i64, text: &str) -> LiveEvent {
        LiveEvent::Final(Segment {
            id: SegmentId::new(),
            meeting: MeetingId("m".into()),
            track,
            start_ms,
            end_ms: start_ms + 1000,
            text: text.into(),
            translation: None,
        })
    }

    fn partial(track: TrackKind, start_ms: i64, text: &str) -> LiveEvent {
        LiveEvent::Partial { track, text: text.into(), start_ms }
    }

    fn texts(lines: &[&crate::transcript::Line]) -> Vec<String> {
        lines.iter().map(|l| l.text.clone()).collect()
    }

    #[test]
    fn keeps_last_three_finals_and_partials() {
        let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
        assert!(caption_lines(&m, 3).is_empty());
        for (i, t) in ["a", "b", "c", "d", "e"].iter().enumerate() {
            m.apply(&fin(TrackKind::Mic, i as i64 * 1000, t));
        }
        m.apply(&partial(TrackKind::Mic, 6000, "f…"));
        m.apply(&partial(TrackKind::System, 6500, "g…"));
        assert_eq!(texts(&caption_lines(&m, 3)), ["c", "d", "e", "f…", "g…"]);
        assert_eq!(texts(&caption_lines(&m, 1)), ["e", "f…", "g…"]);

        let mut few = TranscriptModel::new(AudioPreset::SystemAndMic);
        few.apply(&fin(TrackKind::System, 0, "only"));
        assert_eq!(texts(&caption_lines(&few, 3)), ["only"]);
    }

    #[test]
    fn partials_after_finals() {
        let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
        // A partial that started before a later final still comes after it.
        m.apply(&partial(TrackKind::System, 100, "early partial"));
        m.apply(&fin(TrackKind::Mic, 5000, "late final"));
        let lines = caption_lines(&m, 3);
        assert_eq!(texts(&lines), ["late final", "early partial"]);
        assert!(!lines[0].partial);
        assert!(lines[1].partial);

        let mut only_partials = TranscriptModel::new(AudioPreset::MicOnly);
        only_partials.apply(&partial(TrackKind::Mic, 0, "hel"));
        assert_eq!(texts(&caption_lines(&only_partials, 3)), ["hel"]);
    }

    #[test]
    fn translation_is_primary() {
        let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
        let ev = fin(TrackKind::System, 0, "Hello.");
        let LiveEvent::Final(s) = &ev else { unreachable!() };
        let id = s.id.clone();
        m.apply(&ev);
        assert_eq!(line_text(&m.lines()[0]), LineText::Original("Hello."));
        m.apply(&LiveEvent::Translated { id, text: "你好。".into() });
        assert_eq!(line_text(&m.lines()[0]), LineText::Bilingual { primary: "你好。", secondary: "Hello." });
        m.apply(&partial(TrackKind::Mic, 10, "and"));
        assert_eq!(line_text(&m.lines()[1]), LineText::Partial("and"));
        assert_eq!(speaker_rgb(m.lines()[0].speaker), 0x64D2FF);
        assert_eq!(speaker_rgb(m.lines()[1].speaker), 0xFF9F0A);
        assert_eq!(speaker_rgb("Room"), 0xBF5AF2);
    }
}
