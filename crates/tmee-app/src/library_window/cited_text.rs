//! Text a model wrote about a meeting, beside its transcript.
//!
//! The model read what strangers said, so nothing in its text reaches the network: only citations
//! are links, and images are not loaded.

use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_store::Citation;

use super::transcript_list::speaker_text_color;

/// A citation was clicked: play from here, in media milliseconds.
pub(super) struct PlayFrom(pub i64);

/// The destination of citation links, before the citation's number.
const CITE: &str = "tmee://cite/";

/// The model's Markdown. `find` looks a citation up by its number; `play` gets where a clicked
/// one starts, in media milliseconds.
pub(super) fn cited_text(
    id: SharedString,
    text: SharedString,
    find: impl Fn(u32, &App) -> Option<Citation> + Clone + Send + Sync + 'static,
    play: impl Fn(i64, &mut App) + Send + Sync + 'static,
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
                play(c.start_ms, cx);
            }
        })
        .link_tooltip(move |url, window, cx| {
            let cited = number(url).and_then(|n| hovered(n, cx));
            Tooltip::element(move |_, cx| quote(cited.as_ref(), cx)).build(window, cx)
        })
}

/// Who said what a citation points to.
fn quote(c: Option<&Citation>, cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    v_flex().max_w(px(280.0)).py_1().gap_0p5().text_xs().when_some(c, |d, c| {
        d.child(div().font_weight(FontWeight::SEMIBOLD).text_color(speaker_text_color(&c.speaker, dark)).child(c.speaker.clone()))
            .child(c.text.clone())
    })
}
