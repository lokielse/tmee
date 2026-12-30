//! Text a model wrote about a meeting, beside its transcript.
//!
//! The model read what strangers said, so nothing in its text reaches the network: only citations
//! are links, and images are not loaded.

use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_model::MeetingId;
use tmee_store::{Citation, FolderCitation};

use super::started_at_label;
use super::transcript_list::{SpeakerColors, speaker_rgb, speaker_text_color};

/// A citation was clicked: play from here, in media milliseconds.
pub(super) struct PlayFrom(pub i64);

/// A citation of another meeting was clicked: open it and play from there.
pub(super) struct OpenCited {
    pub meeting: MeetingId,
    /// Media milliseconds.
    pub start_ms: i64,
}

/// The sentence a citation points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cited {
    /// Media milliseconds.
    pub start_ms: i64,
    pub speaker: SharedString,
    /// The speaker's color.
    pub rgb: u32,
    pub text: SharedString,
    /// Not the meeting of the page it is cited on: which one, and what the reader calls it
    /// ("Release sync · Dec 18, 10:02").
    pub meeting: Option<(MeetingId, SharedString)>,
}

impl Cited {
    /// With the color the speaker has on the page of the meeting.
    pub fn colored(self, colors: &SpeakerColors) -> Self {
        Cited { rgb: colors.rgb(&self.speaker), ..self }
    }
}

impl From<&Citation> for Cited {
    fn from(c: &Citation) -> Self {
        Cited { start_ms: c.start_ms, speaker: c.speaker.clone().into(), rgb: speaker_rgb(&c.speaker), text: c.text.clone().into(), meeting: None }
    }
}

impl From<&FolderCitation> for Cited {
    fn from(c: &FolderCitation) -> Self {
        let name = format!("{} · {}", c.title, started_at_label(c.started_at));
        Cited { start_ms: c.start_ms, speaker: c.speaker.clone().into(), rgb: speaker_rgb(&c.speaker), text: c.text.clone().into(), meeting: Some((c.meeting.clone(), name.into())) }
    }
}

/// The destination of citation links, before the citation's number.
const CITE: &str = "tmee://cite/";

/// The model's Markdown. `find` looks a citation up by its number; `play` gets the one that was
/// clicked.
pub(super) fn cited_text(
    id: SharedString,
    text: SharedString,
    find: impl Fn(u32, &App) -> Option<Cited> + Clone + Send + Sync + 'static,
    play: impl Fn(&Cited, &mut App) + Send + Sync + 'static,
) -> TextView {
    let number = |url: &str| url.strip_prefix(CITE)?.parse::<u32>().ok();
    let hovered = find.clone();
    TextView::markdown(id, text)
        .style(TextViewStyle::default().paragraph_gap(rems(0.5)).heading_font_size(|_, _| px(13.0)))
        .selectable(true)
        .text_sm()
        .link(|link, _| link.url.starts_with(CITE).then(|| link.clone()))
        .image_source(|_| ImageSource::Resource(Resource::Embedded(SharedString::default())))
        .on_link_click(move |url, _, _, cx| {
            if let Some(c) = number(url).and_then(|n| find(n, cx)) {
                play(&c, cx);
            }
        })
        .link_tooltip(move |url, window, cx| {
            let cited = number(url).and_then(|n| hovered(n, cx));
            Tooltip::element(move |_, cx| quote(cited.as_ref(), cx)).build(window, cx)
        })
}

/// Who said what a citation points to, and in which meeting when that is another one.
fn quote(c: Option<&Cited>, cx: &App) -> Div {
    let (dark, muted) = (cx.theme().mode.is_dark(), cx.theme().muted_foreground);
    v_flex().max_w(px(280.0)).py_1().gap_0p5().text_xs().when_some(c, |d, c| {
        d.when_some(c.meeting.as_ref(), |d, (_, name)| d.child(div().text_color(muted).child(name.clone())))
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(speaker_text_color(c.rgb, dark)).child(c.speaker.clone()))
            .child(c.text.clone())
    })
}
