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
        // It may start with the space after the last word.
        (_, true) => LineText::Partial(line.text.trim_start()),
        (Some(t), false) => LineText::Bilingual { primary: t, secondary: &line.text },
        (None, false) => LineText::Original(&line.text),
    }
}

/// The colors of speakers that were told apart. The first is hard to tell from `Others`.
const VOICES: [u32; 5] = [0x5AC8FA, 0x30D158, 0xFF6482, 0xAC8EFD, 0x40C8B5];

/// A speaker's color as `0xRRGGBB`: Me orange, Room purple, Others cyan, and for a name the one
/// it has in every meeting where nobody else has it (`SpeakerColors`).
pub fn speaker_rgb(speaker: &str) -> u32 {
    match speaker {
        // Named in the app's language where they are shown.
        t!("Me") => 0xFF9F0A,
        t!("Room") => 0xBF5AF2,
        t!("Others") => 0x64D2FF,
        name => VOICES[name.bytes().fold(0usize, |n, b| (n * 31 + b as usize) % VOICES.len())],
    }
}

/// The colors of one meeting's speakers: no two have the same, as long as there are enough.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpeakerColors(Vec<(String, u32)>);

impl SpeakerColors {
    /// `speakers` as they speak, each as often as they do. Who speaks first keeps the color of
    /// the name.
    pub fn of<'a>(speakers: impl IntoIterator<Item = &'a str>) -> Self {
        let mut names: Vec<&str> = Vec::new();
        for name in speakers {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let others = names.contains(&t!("Others"));
        let mut given: Vec<(String, u32)> = Vec::new();
        for name in names {
            let wanted = speaker_rgb(name);
            let free = |rgb: &u32| given.iter().all(|(_, taken)| taken != rgb);
            // The one that looks like `Others` is given last where they speak as well.
            let apart = |rgb: &u32| free(rgb) && !(others && *rgb == VOICES[0]);
            let rgb = if !VOICES.contains(&wanted) || apart(&wanted) {
                wanted
            } else {
                VOICES.into_iter().find(apart).or_else(|| VOICES.into_iter().find(free)).unwrap_or(wanted)
            };
            given.push((name.to_owned(), rgb));
        }
        SpeakerColors(given)
    }

    /// The color of a speaker, who may not be one of the meeting (any more).
    pub fn rgb(&self, speaker: &str) -> u32 {
        self.0.iter().find(|(name, _)| name == speaker).map_or_else(|| speaker_rgb(speaker), |(_, rgb)| *rgb)
    }
}

#[cfg(target_os = "macos")]
pub use render::*;

#[cfg(target_os = "macos")]
mod render {
    use gpui_kit::*;

    use super::{LineText, line_text, speaker_rgb};
    use crate::transcript::{Line, LineKey, TranscriptModel};

    /// Finals re-measured after a change, besides every partial: translations arrive for recent
    /// lines.
    const REMEASURE_TAIL: usize = 8;

    /// Keeps a virtualized `list` in step with a `TranscriptModel`, re-measuring only the tail.
    /// While the user reads further back, the line at the top stays where it is.
    pub struct ListSync {
        pub list: ListState,
        /// The rows the list was last told about, and how many of them are finals.
        keys: Vec<LineKey>,
        finals: usize,
    }

    fn finals_of(lines: &[Line]) -> usize {
        // Partials always follow every final.
        lines.iter().rposition(|l| !l.partial).map_or(0, |i| i + 1)
    }

    impl ListSync {
        pub fn new(list: ListState) -> Self {
            ListSync { list, keys: Vec::new(), finals: 0 }
        }

        /// Forgets every measured row (the list's scroll position too).
        pub fn reset(&mut self, model: &TranscriptModel) {
            self.keys = model.lines().iter().map(|l| l.key.clone()).collect();
            self.finals = finals_of(model.lines());
            self.list.reset(self.keys.len());
        }

        /// After a model change: updates the changed rows and re-measures the tail, or resets when
        /// the transcript was replaced. Returns `true` when it reset.
        pub fn update(&mut self, model: &TranscriptModel) -> bool {
            let lines = model.lines();
            let finals = finals_of(lines);
            // Another transcript does not start with the same line. One that lost a line further
            // down is the same: an echo was taken back.
            let replaced = match self.keys.first() {
                Some(first) if self.finals > 0 => !lines.iter().any(|l| l.key == *first),
                _ => false,
            };
            if replaced {
                self.reset(model);
                return true;
            }
            let (old_len, len) = (self.keys.len(), lines.len());
            let changed = self.keys.iter().zip(lines).take_while(|(k, l)| **k == l.key).count();
            // `None`: at the end (following, or a bottom-aligned list that is not scrolled).
            let at = self.list.logical_scroll_top();
            let top = (!self.list.is_following_tail() && at.item_ix < old_len)
                .then(|| self.row_now(at.item_ix, changed, lines))
                .flatten()
                .map(|item_ix| ListOffset { item_ix, ..at });

            // Rows come and go at the end only, because a splice over the top row would lose its
            // offset; a row sorted in further up shifts the others, whose heights are measured anew.
            let kept = old_len.min(len);
            self.list.splice(kept..old_len, len - kept);
            if let Some(top) = top {
                let now = self.list.logical_scroll_top();
                if (now.item_ix, now.offset_in_item) != (top.item_ix, top.offset_in_item) {
                    self.list.scroll_to(top);
                }
            }
            self.list.remeasure_items(changed.min(self.finals.saturating_sub(REMEASURE_TAIL)).min(len)..len);

            self.keys.truncate(changed);
            self.keys.extend(lines[changed..].iter().map(|l| l.key.clone()));
            self.finals = finals;
            false
        }

        /// Where the old row `ix` is in `lines`, which equal the old rows before `changed`. A
        /// partial that ended became its track's newest final; `None` if it was dropped.
        fn row_now(&self, ix: usize, changed: usize, lines: &[Line]) -> Option<usize> {
            if ix < changed {
                return Some(ix);
            }
            let find = |f: &dyn Fn(&Line) -> bool| lines[changed..].iter().rposition(f).map(|i| changed + i);
            let key = &self.keys[ix];
            find(&|l| l.key == *key).or_else(|| match key {
                LineKey::Partial(track) => find(&|l| !l.partial && l.track == *track && !self.keys[changed..].contains(&l.key)),
                LineKey::Segment(_) => None,
            })
        }
    }

    /// The speaker color for a dot; `speaker_text_color` for text.
    pub fn speaker_color(speaker: &str) -> Hsla {
        rgb(speaker_rgb(speaker)).into()
    }

    /// Speaker text color: the token as is on dark backgrounds, darkened on light ones.
    pub fn speaker_text_color(speaker: u32, dark: bool) -> Hsla {
        let c: Hsla = rgb(speaker).into();
        if dark { c } else { on_light(c) }
    }

    /// The color as small text needs it on a light surface: the same hue, no lighter than can be
    /// read there (WCAG AA against white, and a little more for surfaces that are not quite).
    pub fn on_light(color: Hsla) -> Hsla {
        let mut c = color;
        while on_white(c) < 4.7 && c.l > 0.0 {
            c.l = (c.l - 0.01).max(0.0);
        }
        c
    }

    /// The contrast of a color with white, 1 to 21.
    pub fn on_white(color: Hsla) -> f32 {
        let c = color.to_rgb();
        let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        1.05 / (0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b) + 0.05)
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
            .text_color(speaker_text_color(speaker_rgb(&line.speaker), dark))
            .child(div().flex_none().size(px(6.0)).rounded_full().bg(speaker_color(&line.speaker)))
            .child(crate::l10n::tr_text(&line.speaker))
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
        // As wide as its list, which gives its rows no width: a long line would not wrap.
        div().w_full().flex().flex_col().child(speaker_label(line, style.dark)).child(line_body(line, style))
    }
}

#[cfg(test)]
mod tests {
    use tmee_core::live::LiveEvent;
    use tmee_model::live::{Segment, SegmentId};
    use tmee_model::{AudioPreset, MeetingId, TrackKind};

    use super::*;
    use crate::transcript::TranscriptModel;

    #[cfg(target_os = "macos")]
    #[test]
    fn speakers_can_be_read_on_a_light_window_and_keep_their_color_on_a_dark_one() {
        for speaker in ["Me", "Room", "Others", "a", "b", "c", "d", "e"] {
            let (light, dark) = (speaker_text_color(speaker_rgb(speaker), false), speaker_text_color(speaker_rgb(speaker), true));
            assert!(on_white(light) >= 4.5, "{speaker}: {}", on_white(light));
            assert!((light.h - dark.h).abs() < 0.001 && light.l > 0.2, "{speaker} is still told by its color");
            assert_eq!(dark, speaker_color(speaker));
        }
    }

    fn fin(track: TrackKind, start_ms: i64, text: &str) -> LiveEvent {
        LiveEvent::Final(Segment {
            speaker: None,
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
        m.apply(&partial(TrackKind::Mic, 10, " and"));
        assert_eq!(line_text(&m.lines()[1]), LineText::Partial("and"));
        assert_eq!(speaker_rgb(&m.lines()[0].speaker), 0x64D2FF);
        assert_eq!(speaker_rgb(&m.lines()[1].speaker), 0xFF9F0A);
        assert_eq!(speaker_rgb("Room"), 0xBF5AF2);
        assert_ne!(speaker_rgb("Speaker 1"), speaker_rgb("Speaker 2"));
    }

    #[test]
    fn speakers_of_one_meeting_have_colors_of_their_own() {
        let distinct = |speakers: &[&str]| {
            let colors = SpeakerColors::of(speakers.iter().copied());
            let mut all: Vec<u32> = speakers.iter().map(|s| colors.rgb(s)).collect();
            all.sort_unstable();
            all.dedup();
            all.len()
        };
        // These two names have the same color of their own.
        assert_eq!(speaker_rgb("Anna Lee"), speaker_rgb("Speaker 2"));
        let colors = SpeakerColors::of(["Anna Lee", "Speaker 2", "Anna Lee"]);
        assert_eq!(colors.rgb("Anna Lee"), speaker_rgb("Anna Lee"), "who speaks first keeps it");
        assert_ne!(colors.rgb("Speaker 2"), colors.rgb("Anna Lee"));
        assert_eq!(distinct(&["Me", "Speaker 1", "Speaker 2", "Speaker 3", "Speaker 4", "Speaker 5"]), 6);
        assert_eq!(distinct(&["a", "b", "c", "d", "e", "f", "g"]), 5, "there are no more");

        // Next to `Others` the color that looks like theirs is the last one.
        let four = ["Others", "a", "b", "c", "d"];
        let colors = SpeakerColors::of(four);
        assert!(four.iter().all(|s| colors.rgb(s) != VOICES[0]), "{colors:?}");
        assert_eq!(distinct(&["Others", "a", "b", "c", "d", "e"]), 6);

        assert_eq!(SpeakerColors::default().rgb("Me"), 0xFF9F0A);
        assert_eq!(SpeakerColors::default().rgb("Speaker 1"), speaker_rgb("Speaker 1"));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod scroll_tests {
    use gpui_kit::{
        AppContext as _, Context, FollowMode, IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Render, Styled as _, TestAppContext,
        VisualTestContext, Window, div, list, point, px, size,
    };
    use tmee_core::live::LiveEvent;
    use tmee_model::live::{Segment, SegmentId};
    use tmee_model::{AudioPreset, MeetingId, TrackKind};

    use super::ListSync;
    use crate::transcript::{LineKey, TranscriptModel};

    const ROW: f32 = 50.0;

    /// Rows of a fixed height.
    struct Rows(ListState);

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(list(self.0.clone(), |_, _, _| div().h(px(ROW)).w_full().into_any_element()).size_full())
        }
    }

    fn draw(cx: &mut VisualTestContext, sync: &ListSync, height: f32) {
        let state = sync.list.clone();
        cx.draw(point(px(0.0), px(0.0)), size(px(100.0), px(height)), |_, cx| cx.new(|_| Rows(state)).into_any_element());
    }

    fn fin(track: TrackKind, start_ms: i64) -> LiveEvent {
        LiveEvent::Final(Segment {
            speaker: None,
            id: SegmentId::new(),
            meeting: MeetingId("m".into()),
            track,
            start_ms,
            end_ms: start_ms + 500,
            text: "text".into(),
            translation: None,
        })
    }

    fn partial(track: TrackKind, start_ms: i64, text: &str) -> LiveEvent {
        LiveEvent::Partial { track, text: text.into(), start_ms }
    }

    /// 20 finals (one per second) and a mic partial, scrolled up by `up` from the end.
    fn scrolled(cx: &mut VisualTestContext, alignment: ListAlignment, height: f32, up: f32) -> (TranscriptModel, ListSync) {
        let mut model = TranscriptModel::new(AudioPreset::SystemAndMic);
        for i in 0..20 {
            model.apply(&fin(TrackKind::System, i * 1000));
        }
        model.apply(&partial(TrackKind::Mic, 20_000, "a"));
        let mut sync = ListSync::new(ListState::new(0, alignment, px(400.0)));
        sync.reset(&model);
        if alignment == ListAlignment::Top {
            sync.list.set_follow_mode(FollowMode::Tail);
        }
        draw(cx, &sync, height);
        // Pinned to the end the position may read "past the last row": start from the top row.
        let top = 21.0 * ROW - height - up;
        sync.list.scroll_to(ListOffset { item_ix: (top / ROW) as usize, offset_in_item: px(top % ROW) });
        draw(cx, &sync, height);
        assert!(!sync.list.is_following_tail());
        (model, sync)
    }

    fn top(model: &TranscriptModel, sync: &ListSync) -> (LineKey, f32) {
        let at = sync.list.logical_scroll_top();
        (model.lines()[at.item_ix].key.clone(), at.offset_in_item.as_f32())
    }

    #[gpui_kit::test]
    fn partials_keep_the_scroll_position(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for alignment in [ListAlignment::Top, ListAlignment::Bottom] {
            let (mut model, mut sync) = scrolled(cx, alignment, 200.0, 30.0);
            let before = sync.list.logical_scroll_top();
            assert_eq!((before.item_ix, before.offset_in_item), (16, px(20.0)));
            // An updated partial, then a new one on the other track.
            for ev in [partial(TrackKind::Mic, 20_000, "a b"), partial(TrackKind::System, 20_500, "c")] {
                model.apply(&ev);
                assert!(!sync.update(&model));
                draw(cx, &sync, 200.0);
                let after = sync.list.logical_scroll_top();
                assert_eq!((after.item_ix, after.offset_in_item), (16, px(20.0)));
                assert!(!sync.list.is_following_tail());
            }
        }
    }

    #[gpui_kit::test]
    fn a_final_sorting_in_above_keeps_the_same_line_on_top(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (mut model, mut sync) = scrolled(cx, ListAlignment::Top, 200.0, 80.0);
        let before = top(&model, &sync);
        // Among the last rows, far above them, and before the first; the mic partial goes away.
        for start_ms in [14_500, 2_500, -1] {
            model.apply(&fin(TrackKind::Mic, start_ms));
            assert!(!sync.update(&model));
            draw(cx, &sync, 200.0);
            assert_eq!(top(&model, &sync), before);
            assert_eq!(sync.list.item_count(), model.lines().len());
        }
    }

    #[gpui_kit::test]
    fn a_line_that_is_taken_back_keeps_the_same_line_on_top(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (mut model, mut sync) = scrolled(cx, ListAlignment::Top, 200.0, 80.0);
        let before = top(&model, &sync);
        assert_eq!(sync.list.logical_scroll_top().item_ix, 15);
        // An echo far above what is read, and one among the rows that show.
        for ix in [3, 17] {
            let LineKey::Segment(id) = model.lines()[ix].key.clone() else { unreachable!() };
            assert!(model.apply(&LiveEvent::Echo { id: Some(id) }));
            assert!(!sync.update(&model), "the reader stays where they are");
            draw(cx, &sync, 200.0);
            assert_eq!(top(&model, &sync), before);
            assert_eq!(sync.list.item_count(), model.lines().len());
        }
        assert_eq!(sync.list.logical_scroll_top().item_ix, 14);
    }

    #[gpui_kit::test]
    fn a_partial_on_top_stays_there_as_its_final(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (mut model, mut sync) = scrolled(cx, ListAlignment::Top, 40.0, 5.0);
        assert_eq!(top(&model, &sync), (LineKey::Partial(TrackKind::Mic), 5.0));
        let ev = fin(TrackKind::Mic, 20_000);
        let LiveEvent::Final(s) = &ev else { unreachable!() };
        let key = LineKey::Segment(s.id.clone());
        model.apply(&partial(TrackKind::System, 20_500, "c"));
        model.apply(&ev);
        sync.update(&model);
        draw(cx, &sync, 40.0);
        assert_eq!(top(&model, &sync), (key, 5.0));
    }

    #[gpui_kit::test]
    fn following_stays_at_the_end_and_a_replaced_transcript_resets(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (mut model, mut sync) = scrolled(cx, ListAlignment::Top, 200.0, 30.0);
        sync.list.set_follow_mode(FollowMode::Tail);
        model.apply(&partial(TrackKind::System, 20_500, "c"));
        sync.update(&model);
        draw(cx, &sync, 200.0);
        assert!(sync.list.is_following_tail());
        assert_eq!(sync.list.logical_scroll_top().item_ix, 22 - 4);

        let mut other = TranscriptModel::new(AudioPreset::SystemAndMic);
        for i in 0..30 {
            other.apply(&fin(TrackKind::System, i * 1000));
        }
        assert!(sync.update(&other));
        assert_eq!(sync.list.item_count(), 30);
    }
}
