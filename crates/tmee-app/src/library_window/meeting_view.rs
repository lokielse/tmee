//! One meeting's page: header (back, title, meta line), the transcript, the player bar and, beside
//! them, its summary (`summary_panel`) or the questions about it (`ask_panel`); those are behind
//! tabs when the page is narrow.
//!
//! Playback: the player opens in the background once the meeting is saved, and reopens when a
//! reload finds other track files (the .caf → .m4a swap). It belongs to the page: leaving the page
//! or closing the window drops it, and a player that opens too late is dropped with its task.
//!
//! Transcribing and translating belong to the app instead (`meeting_jobs`).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::TabBar;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use tmee_capture::macos::player::{Player, VideoFrame};
use tmee_model::live::Segment;
use tmee_model::{AudioPreset, MeetingId, MeetingStatus, TrackKind};
use tmee_store::{Library, Meeting};

use super::export;
use super::live_view::{LiveView, line_row};
use super::meeting_jobs::{
    About, AllReached, Finishing, Jobs, Note, Reached, Services, Work, can_cancel, clear_translation_note, is_finishing, note, reached, running, start_transcription, start_translation,
    wants_translation,
};
use super::review_models::{Progress, Whisper, first_run_mb, seems_installed};
use super::ask_jobs::Subject;
use super::ask_panel::AskPanel;
use super::cited_text::PlayFrom;
use super::summary_panel::SummaryPanel;
use super::transcript_list::{ListSync, SpeakerColors};
use super::view::{SIDEBAR_WIDTH, show_error};
use super::{duration_label, started_at_label};
use crate::app_state::format_elapsed;
use crate::l10n::{tr, tr_text};
use crate::library_location::recording_away;
use crate::menu_model::language_label;
use crate::transcript::{TranscriptModel, TranslationHint};

const POLL: Duration = Duration::from_millis(100);
/// How often the next picture of the video is asked for while it plays. While it does not, `POLL`
/// is enough: a seek brings one picture.
const FRAME: Duration = Duration::from_millis(33);
/// The video takes at most this part of the window's height, so that the transcript below it
/// stays readable.
const VIDEO_SHARE: f32 = 0.45;
const POP_OUT_ICON: &str = "icons/external-link.svg";

/// The user hid the video of screen recordings. Remembered for the next meeting, while Tmee runs.
struct VideoHidden(bool);

impl Global for VideoHidden {}

/// A picture of a screen recording, as GPUI draws it.
pub(super) type Picture = CFRetained<CVPixelBuffer>;

/// Hands a picture of the player over to GPUI.
fn picture(frame: VideoFrame) -> Picture {
    // SAFETY: a `VideoFrame` is one retain of a CVPixelBuffer, which `into_raw` passes on.
    unsafe { CFRetained::from_raw(frame.into_raw().cast()) }
}

/// Width by height; that of most screens for a picture without a height.
fn ratio(picture: &Picture) -> f32 {
    let (width, height) = (CVPixelBufferGetWidth(picture), CVPixelBufferGetHeight(picture));
    if width == 0 || height == 0 { 16.0 / 9.0 } else { width as f32 / height as f32 }
}
/// After the user scrolled, playback leaves the list alone this long.
const SCROLL_REST: Duration = Duration::from_secs(3);
/// Below this width the summary and the questions are behind tabs.
const WIDE: Pixels = px(860.0);

/// What is beside the transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Summary,
    Ask,
}

impl Side {
    const ALL: [Side; 2] = [Side::Summary, Side::Ask];

    fn name(self) -> &'static str {
        match self {
            Side::Summary => tr("Summary"),
            Side::Ask => tr("Ask"),
        }
    }
}

/// A side panel's header was asked for the other panel.
pub(super) struct ShowSide(pub Side);

pub(super) fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width - SIDEBAR_WIDTH < WIDE
}

/// How a side panel's header starts: on a wide page with the switch between the panels, on a
/// narrow one, where the page's tabs do that, with the panel's name.
pub(super) fn side_title(side: Side, window: &Window, on_switch: impl Fn(&Side, &mut Window, &mut App) + 'static) -> AnyElement {
    if is_narrow(window) {
        return div().text_sm().font_weight(FontWeight::SEMIBOLD).child(side.name()).into_any_element();
    }
    let tabs = TabBar::new("side-switch")
        .segmented()
        .small()
        .selected_index(side as usize)
        .on_click(move |ix: &usize, window, cx| on_switch(&Side::ALL[*ix], window, cx))
        .children(Side::ALL.map(Side::name));
    div().debug_selector(|| "side-switch".into()).child(tabs).into_any_element()
}
const SKIP_MS: i64 = 10_000;
/// The icons of "back" and "forward": a pair among those that come with the UI kit.
const SKIP_ICONS: [&str; 2] = ["icons/undo.svg", "icons/redo.svg"];
const RATES: [(f32, &str); 4] = [(1.0, "1×"), (1.25, "1.25×"), (1.5, "1.5×"), (2.0, "2×")];

/// "Dec 18, 10:02 · 48 min · English → Chinese, Simplified"; only the meeting's language when it
/// is not translated, and none when it is unknown.
pub fn meta_line(m: &Meeting, lang_name: impl Fn(&str) -> String) -> String {
    let mut line = format!("{} · {}", started_at_label(m.started_at), duration_label(m.duration_ms));
    if let Some(from) = &m.language {
        line += &format!(" · {}", lang_name(from));
        if let Some(to) = &m.translate_to {
            line += &format!(" → {}", lang_name(to));
        }
    }
    line
}

/// `position_ms` moved by `delta_ms`, inside the recording.
pub fn skip(position_ms: i64, delta_ms: i64, duration_ms: i64) -> i64 {
    position_ms.saturating_add(delta_ms).clamp(0, duration_ms.max(0))
}

/// Name of a BCP 47 language without its region, in the app's language: "English",
/// "Chinese, Simplified".
pub(super) fn language_name(id: &str) -> String {
    let mut parts = id.split(['-', '_']);
    let mut short = parts.next().unwrap_or_default().to_owned();
    if let Some(script) = parts.next().filter(|p| p.len() == 4) {
        short += &format!("-{script}");
    }
    language_label(&short)
}

// ---- who talks when ----

/// One speaker's talk without a longer pause, in milliseconds on the media timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stretch {
    pub start_ms: i64,
    pub end_ms: i64,
    /// As the transcript labels its lines, which is what gives the color.
    pub speaker: SharedString,
}

/// A pause of the same speaker up to this long is drawn as talk: the band under the playback
/// slider shows who has the word, not every breath.
const SAME_TALK_MS: i64 = 2_000;

/// Who talks when, in the order it is drawn: by start, so that whoever talks into somebody
/// else's talk lies on top of it.
pub(super) fn stretches(segments: &[Segment], preset: AudioPreset) -> Vec<Stretch> {
    let mut lines: Vec<&Segment> = segments.iter().filter(|s| s.end_ms > s.start_ms).collect();
    lines.sort_by_key(|s| s.start_ms); // stable
    let mut talk: Vec<Stretch> = Vec::new();
    for s in lines {
        let speaker = s.speaker_label(preset);
        match talk.last_mut() {
            Some(last) if *last.speaker == *speaker && s.start_ms - last.end_ms <= SAME_TALK_MS => last.end_ms = last.end_ms.max(s.end_ms),
            _ => talk.push(Stretch { start_ms: s.start_ms, end_ms: s.end_ms, speaker: SharedString::new(speaker) }),
        }
    }
    talk
}

/// Where a stretch lies on a timeline of `duration_ms`, as parts of its length; `None` when
/// nothing of it does, which is always so while the length is not known (0).
pub(super) fn span(stretch: &Stretch, duration_ms: i64) -> Option<(f32, f32)> {
    let (from, to) = (stretch.start_ms.max(0), stretch.end_ms.min(duration_ms));
    (to > from).then(|| (from as f32 / duration_ms as f32, to as f32 / duration_ms as f32))
}

/// The band itself, as wide as the slider's bar: each stretch in its speaker's color.
fn talk_band(talk: Rc<[Stretch]>, colors: SpeakerColors, duration_ms: i64) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for stretch in talk.iter() {
                let Some((from, to)) = span(stretch, duration_ms) else { continue };
                let left = bounds.left() + bounds.size.width * from;
                // Seen even when it is a few seconds of a long meeting, and never beyond the end.
                let width = (bounds.size.width * (to - from)).max(px(1.0)).min(bounds.right() - left);
                window.paint_quad(fill(Bounds::new(point(left, bounds.top()), size(width, bounds.size.height)), rgb(colors.rgb(&stretch.speaker))));
            }
        },
    )
    .size_full()
}

// ---- playback ----

/// The part of `Player` the page uses; tests fake it.
pub(super) trait Playback: Send {
    fn has_video(&self) -> bool;
    /// The picture of the video at the playback position, if there is one that was not returned
    /// before (`Player::frame`).
    fn frame(&self) -> Option<Picture>;
    /// `title`: of the window the video is shown in.
    fn show_video(&self, title: &str);
    fn play(&self);
    fn pause(&self);
    fn seek(&self, ms: i64);
    fn position_ms(&self) -> i64;
    fn duration_ms(&self) -> i64;
    fn is_playing(&self) -> bool;
    fn set_rate(&self, rate: f32);
}

impl Playback for Player {
    fn has_video(&self) -> bool {
        Player::has_video(self)
    }
    fn frame(&self) -> Option<Picture> {
        Player::frame(self).map(picture)
    }
    fn show_video(&self, title: &str) {
        Player::show_video(self, title)
    }
    fn play(&self) {
        Player::play(self)
    }
    fn pause(&self) {
        Player::pause(self)
    }
    fn seek(&self, ms: i64) {
        Player::seek(self, ms)
    }
    fn position_ms(&self) -> i64 {
        Player::position_ms(self)
    }
    fn duration_ms(&self) -> i64 {
        Player::duration_ms(self)
    }
    fn is_playing(&self) -> bool {
        Player::is_playing(self)
    }
    fn set_rate(&self, rate: f32) {
        Player::set_rate(self, rate)
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct PlaybackTracks {
    audio: Vec<(PathBuf, i64)>,
    screen: Option<(PathBuf, i64)>,
}

/// Opens a player over (file, offset in ms) tracks. Blocks: background threads only.
pub(super) type OpenPlayer = Arc<dyn Fn(&PlaybackTracks) -> Result<Box<dyn Playback>, String> + Send + Sync>;

pub(super) fn open_player() -> OpenPlayer {
    Arc::new(|tracks| {
        let player = match &tracks.screen {
            Some((path, offset)) => Player::open_with_video(&tracks.audio, path, *offset),
            None => Player::open(&tracks.audio),
        }?;
        Ok(Box::new(player))
    })
}

enum PlayerState {
    /// Nothing to open yet: the meeting is still being saved, or the page was left.
    Waiting,
    Opening,
    Ready(Box<dyn Playback>),
    Failed(String),
    /// The folder of the recording is not where the recordings are; the text says where it may be.
    Away(String),
}

fn work_label(work: Work) -> &'static str {
    match work {
        Work::Separating => tr("Identifying speakers…"),
        Work::Refining(Whisper::Small) => tr("Refining with Whisper Small…"),
        Work::Refining(Whisper::Turbo) => tr("Refining with Whisper Turbo…"),
        Work::Restoring => tr("Restoring…"),
        Work::Preparing => tr("Preparing the speech model…"),
        Work::Transcribing => tr("Transcribing…"),
        Work::Translating => tr("Translating…"),
    }
}

/// Something "Review" offers, and what is asked before it starts.
struct ReviewChoice {
    work: Work,
    title: &'static str,
    description: SharedString,
}

/// What "Review" offers, in the order of its menu. A download is as big as its files are, and
/// there is one only while they are not all here (`installed`).
fn review_choices(installed: impl Fn(Option<Whisper>) -> bool) -> Vec<ReviewChoice> {
    let refine = |model, title, how| ReviewChoice {
        work: Work::Refining(model),
        title,
        description: if installed(Some(model)) {
            trf!("Replace recognized speech and refresh translations. {how} Audio stays on your Mac. You can restore the previous transcript.", how = how)
        } else {
            trf!(
                "Replace recognized speech and refresh translations. {how} The first run downloads up to {size} MB from GitHub. Audio stays on your Mac. You can restore the previous transcript.",
                how = how,
                size = first_run_mb(Some(model))
            )
        }
        .into(),
    };
    vec![
        ReviewChoice {
            work: Work::Separating,
            title: tr("Identify speakers"),
            description: if installed(None) {
                tr("Group voices on this Mac and reset existing speaker names. Audio stays on your Mac.").into()
            } else {
                trf!("Group voices on this Mac and reset existing speaker names. The first run downloads up to {size} MB from GitHub. Audio stays on your Mac.", size = first_run_mb(None)).into()
            },
        },
        refine(Whisper::Turbo, tr("Refine with Whisper Turbo"), tr("The more accurate model: two to three times slower than Small, and it needs 2.5 GB of memory.")),
        refine(Whisper::Small, tr("Refine with Whisper Small"), tr("The quick model, for clear speech.")),
        ReviewChoice {
            work: Work::Restoring,
            title: tr("Restore previous transcript"),
            description: tr("Swap this transcript with the previous version, including speaker names and translations.").into(),
        },
    ]
}

/// "Downloading models… 120 of 670 MB"
fn download_label(p: Progress) -> String {
    trf!("Downloading models… {done} of {total} MB", done = p.done / 1_000_000, total = (p.total + 500_000) / 1_000_000)
}

/// What the Review menu offers for one of the meeting's speakers.
#[derive(Debug, PartialEq)]
struct VoiceChoice {
    label: String,
    cluster: i64,
    /// The name to give the speaker, or with `ask` the one they have, to start from.
    name: String,
    /// Asks for a name first.
    ask: bool,
}

/// First what takes one click, the names of those who sound like somebody (`suggested`), then a
/// new name for each speaker (`names`: what they are called now).
fn voice_choices(names: &std::collections::BTreeMap<i64, String>, suggested: &std::collections::BTreeMap<i64, String>) -> Vec<VoiceChoice> {
    let offered = suggested.iter().filter_map(|(&cluster, name)| {
        let label = trf!("Rename {speaker} to {name} (similar voice)", speaker = tr_text(names.get(&cluster)?), name = name);
        Some(VoiceChoice { label, cluster, name: name.clone(), ask: false })
    });
    let asked = names.iter().map(|(&cluster, name)| VoiceChoice { label: trf!("Rename {name}…", name = tr_text(name)), cluster, name: name.clone(), ask: true });
    offered.chain(asked).collect()
}

/// The names that speakers were given lately, to give them again. Not the ones they had before
/// anybody named them, in whichever language.
fn recent_names(lib: &Library) -> Vec<String> {
    lib.recent_speakers(&super::review::default_speaker_names()).unwrap_or_default()
}

/// The back button was clicked.
pub(super) struct Back;

pub(super) struct MeetingView {
    names: std::collections::BTreeMap<i64,String>,
    /// For speakers without a name of their own: the name of whoever they sound like, in another
    /// meeting. Offered, never given.
    suggested: std::collections::BTreeMap<i64, String>,
    has_previous: bool,
    id: MeetingId,
    lib: Library,
    /// Name of the meeting's folder, on the back button.
    folder: SharedString,
    /// `None` while it could not be read.
    meeting: Option<Meeting>,
    /// The last reload failed.
    error: Option<String>,
    model: TranscriptModel,
    list: ListSync,
    /// Set by the list when the user scrolls.
    scrolled_at: Rc<Cell<Option<Instant>>>,

    open: OpenPlayer,
    /// For the slider, which needs its window to change.
    window: AnyWindowHandle,
    player: PlayerState,
    /// What `player` was opened with.
    tracks: PlaybackTracks,
    /// Where to go once the player is open, and whether to play.
    resume: Option<(i64, bool)>,
    /// Dropping it drops the player it may still open.
    opening: Option<Task<()>>,
    /// Runs while playing.
    poll: Option<Task<()>>,
    slider: Entity<SliderState>,
    _slider_sub: Subscription,
    /// Where the slider is being dragged to.
    scrubbing: Option<i64>,
    position_ms: i64,
    duration_ms: i64,
    playing: bool,
    rate: f32,
    /// The line at the playback position.
    current: Option<usize>,
    /// Who talks when, for the band under the slider.
    talk: Rc<[Stretch]>,
    colors: SpeakerColors,
    /// The last picture of the screen recording.
    picture: Option<Picture>,
    /// Asks for the next picture while the video is shown.
    frames: Option<Task<()>>,
    /// The video was drawn the last time the page was: pictures nobody sees are left with the
    /// player, which then has the newest one when the video is drawn again.
    video_drawn: bool,

    pub(super) summary: Entity<SummaryPanel>,
    pub(super) ask: Entity<AskPanel>,
    /// Their citations and their switches.
    _panel_subs: [Subscription; 4],
    side: Side,
    /// On a narrow page: `side` is shown, not the transcript.
    side_tab: bool,

    /// `stop` was called: nothing starts any more.
    left: bool,
    /// Missing translations were asked for since the page opened.
    translated: bool,
    /// Jobs, finishing meetings and settings.
    _globals: [Subscription; 4],
}

impl EventEmitter<Back> for MeetingView {}

impl MeetingView {
    pub fn new(id: MeetingId, lib: Library, folder: SharedString, open: OpenPlayer, window: AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.0));
        let scrolled_at = Rc::new(Cell::new(None));
        list.set_scroll_handler({
            let at = scrolled_at.clone();
            move |_, _, cx| at.set(Some(cx.background_executor().now()))
        });
        let (slider, slider_sub) = Self::new_slider(0, 0, cx);
        let summary = cx.new(|cx| SummaryPanel::new(id.clone(), lib.clone(), cx));
        let ask = cx.new(|cx| AskPanel::new(Subject::Meeting(id.clone()), lib.clone(), cx));
        let panel_subs = [
            cx.subscribe(&summary, |v, _, ev: &PlayFrom, cx| v.play_cited(ev.0, cx)),
            cx.subscribe(&ask, |v, _, ev: &PlayFrom, cx| v.play_cited(ev.0, cx)),
            cx.subscribe(&summary, |v, _, ev: &ShowSide, cx| v.show_side(ev.0, cx)),
            cx.subscribe(&ask, |v, _, ev: &ShowSide, cx| v.show_side(ev.0, cx)),
        ];
        let mut v = MeetingView {
            names: Default::default(),
            suggested: Default::default(),
            has_previous: false,
            id,
            lib,
            folder: folder.clone(),
            meeting: None,
            error: None,
            model: TranscriptModel::new(AudioPreset::SystemAndMic),
            list: ListSync::new(list),
            scrolled_at,
            open,
            window,
            player: PlayerState::Waiting,
            tracks: PlaybackTracks::default(),
            resume: None,
            opening: None,
            poll: None,
            slider,
            _slider_sub: slider_sub,
            scrubbing: None,
            position_ms: 0,
            duration_ms: 0,
            playing: false,
            rate: 1.0,
            current: None,
            talk: Rc::new([]),
            colors: SpeakerColors::default(),
            picture: None,
            frames: None,
            video_drawn: false,
            summary,
            ask,
            _panel_subs: panel_subs,
            side: Side::Summary,
            side_tab: false,
            left: false,
            translated: false,
            _globals: [
                cx.observe_global::<Jobs>(|v, cx| v.reload(v.folder.clone(), cx)),
                cx.observe_global::<Finishing>(|v, cx| v.reload(v.folder.clone(), cx)),
                cx.observe_global::<Services>(|v, cx| v.reload(v.folder.clone(), cx)),
                // Nothing of the meeting changes while something is downloaded for it.
                cx.observe_global::<AllReached>(|_, cx| cx.notify()),
            ],
        };
        v.reload(folder, cx);
        v
    }

    pub fn id(&self) -> &MeetingId {
        &self.id
    }

    #[cfg(test)]
    pub(super) fn side(&self) -> Side {
        self.side
    }

    /// Shows the summary or the questions beside the transcript.
    pub(super) fn show_side(&mut self, side: Side, cx: &mut Context<Self>) {
        self.side = side;
        cx.notify();
    }

    /// A citation was clicked in a side panel.
    fn play_cited(&mut self, ms: i64, cx: &mut Context<Self>) {
        let (this, window) = (cx.weak_entity(), self.window);
        // The event comes from inside the window's own update.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| this.update(cx, |v, cx| v.play_at(ms, window, cx)));
        });
    }

    /// Still recording or being encoded: its files are about to change.
    fn encoding(&self) -> bool {
        self.meeting.as_ref().is_some_and(|m| matches!(m.status, MeetingStatus::Recording | MeetingStatus::Finalizing))
    }

    /// Still being saved: encoding, or the live transcript is still being written.
    fn busy(&self, cx: &App) -> bool {
        self.encoding() || is_finishing(&self.id, cx)
    }

    /// Reads the meeting again, keeping the scroll position and playback.
    pub fn reload(&mut self, folder: SharedString, cx: &mut Context<Self>) {
        if self.left {
            return;
        }
        self.folder = folder;
        self.error = self.load(cx).err().map(|e| trf!("Couldn't read this meeting: {error}", error = e));
        match running(&self.id, cx) {
            Some(Work::Translating) => self.translated = true,
            Some(_) => {}
            None => self.translate_once(cx),
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) -> tmee_store::Result<()> {
        let meeting = self.lib.meeting(&self.id)?;
        let segments = self.lib.segments(&self.id)?;
        self.names = segments.iter().filter_map(|s| s.speaker.as_ref().map(|sp| (sp.cluster, sp.name.clone()))).collect();
        self.suggested = tmee_core::voices::suggested_names(&self.lib, &self.id)?;
        self.has_previous = self.lib.has_previous(&self.id)?;
        let model = TranscriptModel::from_segments(&segments, meeting.audio_preset);
        let tracks = self.lib.tracks(&self.id)?;
        let preset = meeting.audio_preset;
        self.meeting = Some(meeting);
        self.set_model(model);
        self.talk = stretches(&segments, preset).into();
        self.colors = SpeakerColors::of(self.model.lines().iter().map(|l| l.speaker.as_str()));
        let encoding = self.encoding();
        self.summary.update(cx, |p, cx| {
            p.colors = self.colors.clone();
            p.refresh(&segments, preset, encoding, cx);
        });
        self.ask.update(cx, |p, cx| {
            p.colors = self.colors.clone();
            p.refresh(!segments.is_empty(), encoding, cx);
        });

        let dir = self.lib.meeting_dir(&self.id);
        let audio = tracks.iter().filter(|t| matches!(t.kind, TrackKind::System | TrackKind::Mic));
        let screen = tracks.iter().find(|t| t.kind == TrackKind::Screen);
        let tracks = PlaybackTracks {
            audio: audio.map(|t| (dir.join(&t.file_name), t.start_offset_ms)).collect(),
            screen: screen.map(|t| (dir.join(&t.file_name), t.start_offset_ms)),
        };
        if self.encoding() {
            self.close_player();
        } else if matches!(self.player, PlayerState::Waiting) || tracks != self.tracks {
            self.open_player(tracks, cx);
        }
        Ok(())
    }

    fn set_model(&mut self, model: TranscriptModel) {
        let (old, new) = (self.model.lines(), model.lines());
        if old == new {
            return;
        }
        let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let len = new.len();
        // `update` re-measures only the tail, but a translation may arrive for any line.
        if !self.list.update(&model) {
            self.list.list.remeasure_items(same..len);
        }
        self.model = model;
        self.current = self.model.line_at(self.position_ms);
    }

    /// Fills in missing translations, once per visit; drops the last translation's note when
    /// none are wanted or missing (any more).
    fn translate_once(&mut self, cx: &mut Context<Self>) {
        let Some(meeting) = &self.meeting else { return };
        if self.model.lines().is_empty() || self.busy(cx) {
            return;
        }
        if self.model.lines().iter().all(|l| l.translation.is_some()) || !wants_translation(meeting, cx) {
            return clear_translation_note(&self.id, cx);
        }
        if self.translated {
            return;
        }
        start_translation(&self.lib, &self.id, cx);
        self.translated = running(&self.id, cx).is_some();
    }

    /// What the job running for this meeting is doing, in words.
    fn working(&self, cx: &App) -> Option<String> {
        let work = running(&self.id, cx)?;
        Some(match reached(&self.id, cx) {
            Some(Reached::Download(p)) => download_label(p),
            Some(Reached::Percent(p)) => format!("{} {p}%", work_label(work)),
            None => work_label(work).into(),
        })
    }

    /// "Cancel" for a job that can be stopped: a download, a review.
    fn cancel_button(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let id = self.id.clone();
        can_cancel(&self.id, cx).then(|| {
            let button = Button::new("cancel-job").ghost().xsmall().label(tr("Cancel")).on_click(move |_, _, cx| super::meeting_jobs::cancel(&id, cx));
            div().flex_none().debug_selector(|| "cancel-job".into()).child(button)
        })
    }

    /// Engines are there, the meeting is saved and no job runs for it.
    fn can_transcribe(&self, cx: &App) -> bool {
        cx.has_global::<Services>() && !self.busy(cx) && running(&self.id, cx).is_none()
    }

    fn transcribe(&mut self, cx: &mut Context<Self>) {
        if self.can_transcribe(cx) {
            start_transcription(&self.lib, &self.id, cx);
        }
    }

    /// Asks before replacing the transcript with a new one.
    fn confirm_transcribe_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .confirm()
                .title(tr("Transcribe this recording again?"))
                .description(tr("The current transcript and its translation are replaced."))
                .ok_text(tr("Transcribe again"))
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |v, cx| v.transcribe(cx));
                    true
                })
        });
    }

    // ---- playback ----

    fn close_player(&mut self) {
        self.opening = None;
        self.poll = None;
        self.frames = None;
        self.picture = None;
        self.player = PlayerState::Waiting;
        self.scrubbing = None;
        self.playing = false;
    }

    /// The page is being left: playback stops now, not when the last frame showing it is gone.
    pub fn stop(&mut self) {
        self.left = true;
        self.close_player();
    }

    fn open_player(&mut self, tracks: PlaybackTracks, cx: &mut Context<Self>) {
        if matches!(self.player, PlayerState::Ready(_)) {
            self.resume = Some((self.position_ms, self.playing));
        }
        self.close_player();
        self.player = PlayerState::Opening;
        self.tracks = tracks.clone();
        cx.notify();
        let open = self.open.clone();
        let (root, id) = (self.lib.media_root(), self.id.clone());
        let settings = cx.try_global::<Services>().map(|s| s.settings.clone()).unwrap_or_default();
        let away = move || recording_away(&root, settings.media_away_at.as_deref(), settings.media_unknown, &id.0);
        self.opening = Some(cx.spawn(async move |this, cx| {
            let opened = cx.background_spawn(async move { open(&tracks).map_err(|e| away().map_or(PlayerState::Failed(e), PlayerState::Away)) }).await;
            let _ = this.update(cx, |v, cx| v.opened(opened, cx));
        }));
    }

    /// Tries again to open the player, with the files the meeting has now.
    fn retry_player(&mut self, cx: &mut Context<Self>) {
        let failed = std::mem::replace(&mut self.player, PlayerState::Waiting);
        self.reload(self.folder.clone(), cx);
        // The meeting could not be read: it can be tried again.
        if self.error.is_some() && matches!(self.player, PlayerState::Waiting) {
            self.player = failed;
        }
    }

    fn opened(&mut self, opened: Result<Box<dyn Playback>, PlayerState>, cx: &mut Context<Self>) {
        let (at, play) = self.resume.take().unwrap_or_default();
        match opened {
            Ok(p) => {
                self.duration_ms = p.duration_ms();
                self.position_ms = skip(at, 0, self.duration_ms);
                p.set_rate(self.rate);
                if self.position_ms > 0 {
                    p.seek(self.position_ms);
                }
                (self.slider, self._slider_sub) = Self::new_slider(self.position_ms, self.duration_ms, cx);
                self.player = PlayerState::Ready(p);
                self.current = self.model.line_at(self.position_ms);
                self.watch(cx);
                if play {
                    self.play(cx);
                }
            }
            Err(state) => self.player = state,
        }
        cx.notify();
    }

    /// There is a screen recording to show, and the user did not hide it.
    fn shows_video(&self, cx: &App) -> bool {
        matches!(&self.player, PlayerState::Ready(p) if p.has_video()) && !cx.try_global::<VideoHidden>().is_some_and(|hidden| hidden.0)
    }

    /// Asks for the pictures of the video for as long as it is shown, and stops when it is not.
    fn watch(&mut self, cx: &mut Context<Self>) {
        if !self.shows_video(cx) {
            self.frames = None;
            return;
        }
        self.frames = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(playing) = this.read_with(cx, |v, _| v.playing) else { break };
                cx.background_executor().timer(if playing { FRAME } else { POLL }).await;
                if this.update(cx, |v, cx| v.take_picture(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Without a new picture the last one stays.
    fn take_picture(&mut self, cx: &mut Context<Self>) {
        let PlayerState::Ready(p) = &self.player else { return };
        if !self.video_drawn {
            return;
        }
        if let Some(picture) = p.frame() {
            self.picture = Some(picture);
            cx.notify();
        }
    }

    /// Hides the video, or shows it again.
    fn toggle_video(&mut self, cx: &mut Context<Self>) {
        let hidden = cx.try_global::<VideoHidden>().is_some_and(|hidden| hidden.0);
        cx.set_global(VideoHidden(!hidden));
        self.watch(cx);
        cx.notify();
    }

    /// The video in a window of its own, which can be as large as a screen.
    fn pop_out_video(&self) {
        if let PlayerState::Ready(p) = &self.player {
            p.show_video(&self.video_title());
        }
    }

    fn new_slider(position_ms: i64, duration_ms: i64, cx: &mut Context<Self>) -> (Entity<SliderState>, Subscription) {
        // In whole seconds, also for the arrow keys; at least 1 ms so that an empty range is valid.
        let slider = cx.new(|_| SliderState::new().max(duration_ms.max(1) as f32).step(1000.0).default_value(position_ms as f32));
        let sub = cx.subscribe(&slider, move |v, _, ev: &SliderEvent, cx| match ev {
            SliderEvent::Change(to) => {
                v.scrubbing = Some(to.end() as i64);
                cx.notify();
            }
            SliderEvent::Release(to) => {
                let (to, this) = (to.end() as i64, cx.weak_entity());
                let window = v.window;
                // The event comes from inside the window's own update.
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| this.update(cx, |v, cx| v.seek(to, window, cx)));
                });
            }
        });
        (slider, sub)
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        let PlayerState::Ready(p) = &self.player else { return };
        p.play();
        self.playing = true;
        let window = self.window;
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                match window.update(cx, |_, window, cx| this.update(cx, |v, cx| v.tick(window, cx))) {
                    Ok(Ok(true)) => {}
                    _ => break,
                }
            }
        }));
        cx.notify();
    }

    /// Follows the player; `false` once it stopped (paused or at the end).
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let PlayerState::Ready(p) = &self.player else { return false };
        self.playing = p.is_playing();
        let position = p.position_ms();
        self.show_position(position, window, cx);
        if self.playing {
            self.follow(cx);
        }
        self.playing
    }

    fn show_position(&mut self, position_ms: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.position_ms = position_ms;
        self.current = self.model.line_at(position_ms);
        if self.scrubbing.is_none() {
            self.slider.update(cx, |s, cx| s.set_value(position_ms as f32, window, cx));
        }
        cx.notify();
    }

    /// Scrolls to the current line when it is not wholly visible, unless the user just scrolled.
    fn follow(&self, cx: &App) {
        let resting = self.scrolled_at.get().is_some_and(|at| cx.background_executor().now().duration_since(at) < SCROLL_REST);
        let Some(ix) = self.current.filter(|_| !resting) else { return };
        let list = &self.list.list;
        let view = list.viewport_bounds();
        let visible = list.bounds_for_item(ix).is_some_and(|b| b.top() >= view.top() && b.bottom() <= view.bottom());
        if !visible {
            list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.0) });
        }
    }

    fn seek(&mut self, ms: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.scrubbing = None;
        let PlayerState::Ready(p) = &self.player else { return };
        let to = skip(ms, 0, self.duration_ms);
        p.seek(to);
        self.scrolled_at.set(None);
        self.show_position(to, window, cx);
        self.follow(cx);
    }

    fn skip_by(&mut self, delta_ms: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.seek(skip(self.position_ms, delta_ms, self.duration_ms), window, cx);
    }

    fn play_from(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(start) = self.model.lines().get(line).map(|l| l.start_ms) {
            self.play_at(start, window, cx);
        }
    }

    /// Plays from `start`; asked while the player opens, it plays once it is open.
    pub(super) fn play_at(&mut self, start: i64, window: &mut Window, cx: &mut Context<Self>) {
        match self.player {
            PlayerState::Ready(_) => {
                self.seek(start, window, cx);
                self.play(cx);
            }
            PlayerState::Opening => self.resume = Some((start, true)),
            PlayerState::Waiting | PlayerState::Failed(_) | PlayerState::Away(_) => {}
        }
    }

    /// Plays or pauses; `false` when there is nothing to play.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let PlayerState::Ready(p) = &self.player else { return false };
        if p.is_playing() {
            p.pause();
            self.poll = None;
            self.tick(window, cx);
        } else {
            self.play(cx);
        }
        true
    }

    fn set_rate(&mut self, rate: f32, cx: &mut Context<Self>) {
        self.rate = rate;
        if let PlayerState::Ready(p) = &self.player {
            p.set_rate(rate);
        }
        cx.notify();
    }

    // ---- rendering ----

    fn render_review(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let has_lines = !self.model.lines().is_empty();
        let blocked = !self.can_transcribe(cx)
            || matches!(
                super::summary_jobs::state(&self.id, cx),
                Some(super::summary_jobs::SummaryState::Writing(_) | super::summary_jobs::SummaryState::Waiting)
            );
        let (names, suggested) = (self.names.clone(), self.suggested.clone());
        let restore = self.has_previous;
        Button::new("review")
            .outline()
            .xsmall()
            .label(tr("Review"))
            .dropdown_caret(true)
            .disabled(blocked)
            .dropdown_menu(move |mut menu, _, _| {
                for ReviewChoice { work, title, description } in review_choices(seems_installed) {
                    if work == Work::Restoring && !restore {
                        continue;
                    }
                    let this = this.clone();
                    let item = PopupMenuItem::new(title).disabled(work == Work::Separating && !has_lines);
                    menu = menu.item(item.on_click(move |_, window, cx| {
                        let (this, description) = (this.clone(), description.clone());
                        window.open_alert_dialog(cx, move |alert, _, _| {
                            let this = this.clone();
                            alert.confirm().title(title).description(description.clone()).ok_text(tr("Continue")).on_ok(move |_, _, cx| {
                                let _ = this.update(cx, |v, cx| {
                                    if v.can_transcribe(cx) {
                                        super::meeting_jobs::start_review(&v.lib, &v.id, work, cx);
                                    }
                                });
                                true
                            })
                        });
                    }));
                }
                if !names.is_empty() {
                    menu = menu.separator();
                }
                for VoiceChoice { label, cluster, name, ask } in voice_choices(&names, &suggested) {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |v, cx| v.choose_voice(cluster, &name, ask, window, cx));
                    }));
                }
                menu
            })
    }

    /// What a click on one of `voice_choices` does: gives the name, or with `ask` asks for one.
    fn choose_voice(&mut self, cluster: i64, name: &str, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ask { self.rename_voice(cluster, name, window, cx) } else { self.name_voice(cluster, name, cx) }
    }

    /// Gives the speaker a name in this meeting.
    fn name_voice(&mut self, cluster: i64, name: &str, cx: &mut Context<Self>) {
        let result = self.lib.rename_speaker(&self.id, cluster, name).map_err(|e| e.to_string());
        self.reload(self.folder.clone(), cx);
        show_error(result, cx);
    }

    fn rename_voice(&self, cluster: i64, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::input::{Input, InputState};
        let field = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let sounds_like = self.suggested.get(&cluster).cloned();
        // The name that is offered above is not offered again below.
        let recent: Vec<String> = recent_names(&self.lib).into_iter().filter(|name| Some(name) != sounds_like.as_ref()).collect();
        let this = cx.weak_entity();
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                field.focus_handle(cx).focus(window, cx);
                field.update(cx, |s, cx| s.select_all(window, cx));
            }
            let mut body = v_flex().gap_2().child(Input::new(&field));
            if let Some(name) = &sounds_like {
                let (field, name) = (field.clone(), name.clone());
                let button = Button::new("sounds-like").xsmall().outline().label(name.clone()).on_click(move |_, window, cx| {
                    field.update(cx, |s, cx| s.set_value(name.clone(), window, cx));
                });
                body = body.child(div().text_xs().child(tr("Sounds like"))).child(h_flex().child(div().debug_selector(|| "sounds-like".into()).child(button)));
            }
            if !recent.is_empty() {
                let buttons = recent.iter().enumerate().map(|(i, name)| {
                    let (field, name) = (field.clone(), name.clone());
                    Button::new(("recent", i))
                        .xsmall()
                        .outline()
                        .label(name.clone())
                        .on_click(move |_, window, cx| {
                            field.update(cx, |s, cx| s.set_value(name.clone(), window, cx));
                        })
                });
                body = body
                    .child(div().text_xs().child(tr("Recent names")))
                    .child(h_flex().debug_selector(|| "recent-names".into()).flex_wrap().gap_1().children(buttons));
            }
            let save: Rc<dyn Fn(&mut App)> = Rc::new({
                let (this, field) = (this.clone(), field.clone());
                move |cx| {
                    let name = field.read(cx).value().to_string();
                    let _ = this.update(cx, |v, cx| v.name_voice(cluster, &name, cx));
                }
            });
            let entered = save.clone();
            // Enter in the field: the dialog closes with it, like with the button.
            let dialog = dialog.on_ok(move |_, _, cx| {
                entered(cx);
                true
            });
            dialog.title(tr("Rename speaker in this meeting")).w(px(390.0)).child(body).footer(
                gpui_kit::component::dialog::DialogFooter::new()
                    .child(Button::new("cancel").label(tr("Cancel")).on_click(|_, w, cx| w.close_dialog(cx)))
                    .child(
                        div()
                            .debug_selector(|| "save-speaker".into())
                            .child(Button::new("save").primary().label(tr("Save")).on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                save(cx);
                            })),
                    ),
            )
        });
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let export = self.render_export(cx);
        let review = self.render_review(cx);
        let t = cx.theme();
        let has_lines = !self.model.lines().is_empty();
        // Without lines the page itself says so.
        let working = self.working(cx).filter(|_| has_lines || running(&self.id, cx) == Some(Work::Translating));
        let cancel = self.cancel_button(cx).filter(|_| working.is_some());
        let can_transcribe = self.can_transcribe(cx);
        let (title, meta) = match &self.meeting {
            Some(m) => (m.title.clone(), meta_line(m, language_name)),
            None => Default::default(),
        };
        v_flex()
            .flex_none()
            .items_start()
            .px(px(18.0))
            .pt_2()
            .pb(px(10.0))
            .border_b_1()
            .border_color(t.border)
            .child(
                Button::new("back")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronLeft)
                    .label(self.folder.clone())
                    .text_color(t.primary)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Back))),
            )
            .child(
                h_flex()
                    .mt_1()
                    .w_full()
                    .gap_3()
                    .child(div().flex_1().min_w_0().truncate().text_size(px(17.0)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(review)
                    .when(has_lines, |d| {
                        d.child(export).child(
                            div().flex_none().debug_selector(|| "transcribe-again".into()).child(
                                Button::new("transcribe-again")
                                    .outline()
                                    .xsmall()
                                    .label(tr("Transcribe again"))
                                    .tooltip(tr("Replace the transcript with a new one made from the recording"))
                                    .disabled(!can_transcribe)
                                    .on_click(cx.listener(|v, _, window, cx| v.confirm_transcribe_again(window, cx))),
                            ),
                        )
                    }),
            )
            .child(
                // What the job does goes below the meeting's line when there is no room beside it.
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_x_2()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child(meta)
                    .when_some(working, |d, label| d.child(h_flex().flex_none().gap_2().child(Spinner::new().xsmall()).child(label).children(cancel))),
            )
    }

    fn render_export(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let lines = export::Lines { any: true, translated: self.model.lines().iter().any(|l| l.translation.is_some()) };
        Button::new("export").outline().xsmall().label(tr("Export")).dropdown_caret(true).disabled(self.busy(cx)).dropdown_menu(move |menu, _, _| {
            let this = this.clone();
            export::menu(menu, lines, move |format, cx| {
                let _ = this.update(cx, |v, cx| {
                    // The summary the page shows.
                    let summary = v.summary.read(cx).summary().cloned();
                    export::save(&v.lib, &v.id, format, summary, cx, show_error);
                });
            })
        })
    }

    /// Instead of lines: why there are none, and "Transcribe" when that can help.
    fn render_empty(&self, note: Option<Note>, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let body = v_flex().flex_1().items_center().justify_center().gap_3().px_8().text_sm().text_color(t.muted_foreground);
        let working = |label: String| h_flex().gap_2().child(Spinner::new().xsmall()).child(label);
        if self.meeting.is_none() {
            return body.children(self.error.clone());
        }
        let body = body.children(self.error.clone());
        if self.busy(cx) {
            return body.child(tr("Still being saved…"));
        }
        match self.working(cx) {
            Some(label) => body.child(working(label).children(self.cancel_button(cx))),
            None => body
                .child(tr("No transcript yet"))
                .when_some(note, |d, n| d.child(div().max_w(px(360.0)).text_center().text_xs().child(n.text)))
                .child(
                    Button::new("transcribe")
                        .primary()
                        .small()
                        .label(tr("Transcribe"))
                        .disabled(!self.can_transcribe(cx))
                        .on_click(cx.listener(|v, _, _, cx| v.transcribe(cx))),
                ),
        }
    }

    /// Every line, virtualized; a click plays from it.
    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        list(self.list.list.clone(), move |ix, _, cx| {
            let Some(view) = this.upgrade() else { return div().into_any_element() };
            let v = view.read(cx);
            let Some(line) = v.model.lines().get(ix) else { return div().into_any_element() };
            let t = cx.theme();
            let (current, this) = (v.current == Some(ix), this.clone());
            div()
                .id(("line", ix))
                .cursor_pointer()
                .when(current, |d| d.bg(t.list_active))
                .when(!current, |d| d.hover(|d| d.bg(t.list_hover)))
                .child(line_row(line, v.colors.rgb(&line.speaker), t))
                .on_click(move |_, window, cx| {
                    let _ = this.update(cx, |v, cx| v.play_from(ix, window, cx));
                })
                .into_any_element()
        })
        .size_full()
        .py(px(6.0))
    }

    /// What the window of the screen recording is called: the meeting, and what it shows of it.
    fn video_title(&self) -> String {
        let meeting = self.meeting.as_ref().map_or("Tmee", |m| m.title.as_str());
        format!("{meeting} — {}", tr("Screen recording"))
    }

    /// The screen recording above the transcript: as wide as the page, as high as its pictures
    /// make it, and not higher than its share of the window. A click plays or pauses.
    fn render_video(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.shows_video(cx) {
            return None;
        }
        let room = window.viewport_size().height * VIDEO_SHARE;
        let pop_out = Button::new("pop-out-video")
            .ghost()
            .xsmall()
            .icon(Icon::empty().path(POP_OUT_ICON).text_color(gpui_kit::white()))
            .tooltip(tr("Open in a separate window"))
            .on_click(cx.listener(|v, _, _, cx| {
                // Not a click on the video below it.
                cx.stop_propagation();
                v.pop_out_video();
            }));
        // As wide as the page where that is not too high; else as high as it may be, in the middle
        // of a black row.
        let screen = div()
            .w_full()
            .max_h(room)
            .aspect_ratio(self.picture.as_ref().map_or(16.0 / 9.0, ratio))
            .debug_selector(|| "video-picture".into())
            .when_some(self.picture.clone(), |d, picture| d.child(surface(picture).size_full()));
        Some(
            div()
                .id("video")
                .debug_selector(|| "video".into())
                .relative()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .bg(gpui_kit::black())
                .child(screen)
                .child(div().absolute().top_1p5().right_1p5().rounded_md().bg(gpui_kit::black().opacity(0.45)).debug_selector(|| "pop-out-video".into()).child(pop_out))
                .on_click(cx.listener(|v, _, window, cx| {
                    v.toggle(window, cx);
                }))
                .into_any_element(),
        )
    }

    fn render_player(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        let bar = h_flex().flex_none().h(px(52.0)).w_full().gap(px(10.0)).px(px(16.0)).border_t_1().border_color(t.border).bg(t.sidebar);
        let ready = match &self.player {
            PlayerState::Failed(_) | PlayerState::Away(_) => {
                let text = match &self.player {
                    PlayerState::Away(why) => why.clone(),
                    PlayerState::Failed(e) => trf!("Can't play this recording: {error}", error = e),
                    _ => String::new(),
                };
                let said = div().flex_1().min_w_0().debug_selector(|| "no-player".into()).line_clamp(2).text_xs().text_color(t.muted_foreground).child(text);
                return bar.child(said).child(
                    div().flex_none().debug_selector(|| "retry-player".into()).child(
                        Button::new("retry-player")
                            .outline()
                            .xsmall()
                            .label(tr("Try again"))
                            .on_click(cx.listener(|v, _, _, cx| v.retry_player(cx))),
                    ),
                );
            }
            PlayerState::Ready(_) => true,
            PlayerState::Waiting | PlayerState::Opening => false,
        };
        let time = |ms: i64| {
            let text = if ready { format_elapsed(Duration::from_millis(ms.max(0) as u64)) } else { "--:--".to_owned() };
            div().flex_none().text_xs().text_color(t.muted_foreground).child(text)
        };
        let rate = self.rate;
        let label = RATES.iter().find(|(r, _)| *r == rate).map_or("1×", |(_, l)| l);
        let this = cx.weak_entity();
        bar.child(
            Button::new("play")
                .primary()
                .rounded(ButtonRounded::Size(px(15.0)))
                .size(px(30.0))
                .icon(if self.playing { IconName::Pause } else { IconName::Play })
                .tooltip(if self.playing { tr("Pause (Space)") } else { tr("Play (Space)") })
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| {
                    v.toggle(window, cx);
                })),
        )
        .child(
            Button::new("back-10")
                .ghost()
                .xsmall()
                .icon(Icon::empty().path(SKIP_ICONS[0]))
                .label("10")
                .tooltip(tr("Back 10 seconds"))
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| v.skip_by(-SKIP_MS, window, cx))),
        )
        .child(
            Button::new("forward-10")
                .ghost()
                .xsmall()
                .icon(Icon::empty().path(SKIP_ICONS[1]))
                .label("10")
                .tooltip(tr("Forward 10 seconds"))
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| v.skip_by(SKIP_MS, window, cx))),
        )
        .child(time(self.scrubbing.unwrap_or(self.position_ms)))
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .debug_selector(|| "playback-slider".into())
                .child(Slider::new(&self.slider).bg(t.primary).text_color(gpui_kit::white()).disabled(!ready).accessibility_label(tr("Playback position")))
                // Below the bar and its thumb, in the room the slider leaves there.
                .when(ready && !self.talk.is_empty(), |d| {
                    d.child(div().absolute().left_0().right_0().bottom_0().h(px(3.0)).debug_selector(|| "talk-band".into()).child(talk_band(self.talk.clone(), self.colors.clone(), self.duration_ms)))
                }),
        )
        .child(time(self.duration_ms))
        .when(matches!(&self.player, PlayerState::Ready(p) if p.has_video()), |bar| {
            let label = if self.shows_video(cx) { tr("Hide video") } else { tr("Show video") };
            bar.child(
                div()
                    .flex_none()
                    .debug_selector(|| "show-video".into())
                    .child(Button::new("show-video").outline().xsmall().label(label).on_click(cx.listener(|v, _, _, cx| v.toggle_video(cx)))),
            )
        })
        .child(
            Button::new("rate").outline().xsmall().label(label).tooltip(tr("Playback speed")).disabled(!ready).dropdown_menu(move |mut menu, _, _| {
                for (r, label) in RATES {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(r == rate).on_click(move |_, _, cx| {
                        let _ = this.update(cx, |v, cx| v.set_rate(r, cx));
                    }));
                }
                menu
            }),
        )
    }
}

impl MeetingView {
    /// The transcript, or why there is none, with the notes about it above.
    fn render_transcript(&self, cx: &mut Context<Self>) -> Div {
        let note = note(&self.id, cx);
        let page = v_flex().flex_1().min_h_0().w_full().debug_selector(|| "transcript".into());
        if self.model.lines().is_empty() {
            return page.child(self.render_empty(note, cx));
        }
        let (hint, mut problem) = match note {
            Some(n) if matches!(n.about, About::TranslationLanguage | About::TranslationProvider) => {
                (Some(TranslationHint { text: n.text, by_provider: n.about == About::TranslationProvider }), None)
            }
            n => (None, n.map(|n| n.text)),
        };
        if self.error.is_some() {
            problem = self.error.clone();
        }
        page.children(LiveView::render_notes(problem, hint, cx.theme())).child(div().flex_1().min_h_0().child(self.render_list(cx)))
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs = TabBar::new("page-tabs")
            .segmented()
            .small()
            .selected_index(if self.side_tab { 1 + self.side as usize } else { 0 })
            .on_click(cx.listener(|v, ix: &usize, _, cx| {
                v.side_tab = *ix > 0;
                if let Some(side) = ix.checked_sub(1) {
                    v.side = Side::ALL[side];
                }
                cx.notify();
            }))
            .children([tr("Transcript"), Side::Summary.name(), Side::Ask.name()]);
        h_flex().flex_none().justify_center().py_1p5().border_b_1().border_color(cx.theme().border).child(div().debug_selector(|| "page-tabs".into()).child(tabs))
    }
}

impl Render for MeetingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex().size_full().min_w_0().child(self.render_header(cx));
        let side: AnyView = match self.side {
            Side::Summary => self.summary.clone().into(),
            Side::Ask => self.ask.clone().into(),
        };
        // Above the transcript, and gone with it when a narrow page shows something else.
        let video = if is_narrow(window) && self.side_tab { None } else { self.render_video(window, cx) };
        self.video_drawn = video.is_some();
        if is_narrow(window) {
            let page = page.child(self.render_tabs(cx));
            let page = if self.side_tab { page.child(div().flex_1().min_h_0().w_full().child(side)) } else { page.children(video).child(self.render_transcript(cx)) };
            return page.child(self.render_player(cx)).into_any_element();
        }
        let page = page.children(video).child(self.render_transcript(cx)).child(self.render_player(cx));
        h_resizable("meeting-page")
            .child(resizable_panel().child(page))
            .child(resizable_panel().size(px(340.0)).size_range(px(280.0)..px(520.0)).fixed().child(side))
            .into_any_element()
    }
}

/// Fakes shared with the main window's tests.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use tmee_model::fake::{FakeStt, FakeTranslator};
    use tmee_model::live::{Segment, SegmentId, SttEngine, SttStream, SttUpdate, Translator};
    use tmee_model::{AudioPreset, MeetingId, MeetingStatus, TrackKind};
    use tmee_store::{Library, NewMeeting, TrackRecord};

    use std::ptr::NonNull;

    use objc2_core_foundation::CFRetained;
    use objc2_core_video::CVPixelBufferCreate;
    use tmee_capture::macos::player::FRAME_FORMAT;

    use super::super::meeting_jobs::Services;
    use super::{MeetingView, OpenPlayer, Picture, Playback};
    use crate::ai::test_support::ai;
    use crate::app_state::LiveFactory;
    use crate::settings::Settings;

    /// What every fake player opened through `Players::opener` did.
    #[derive(Default)]
    pub struct Players {
        pub opened: Mutex<Vec<Vec<(PathBuf, i64)>>>,
        pub shown: Mutex<Option<(PathBuf, i64)>>,
        /// The title the video was last shown with.
        pub shown_as: Mutex<String>,
        /// How many new pictures a player with video still has, and how large they are.
        pub pictures: AtomicUsize,
        pub picture_size: Mutex<(usize, usize)>,
        /// How often a player with video was asked for a picture.
        pub asked_for_pictures: AtomicUsize,
        pub alive: AtomicUsize,
        pub playing: AtomicUsize,
        pub position: AtomicI64,
        pub fail: Mutex<Option<String>>,
        pub rates: Mutex<Vec<f32>>,
    }

    pub const DURATION_MS: i64 = 100_000;

    /// An empty picture of this size, of the kind the player hands out.
    pub fn a_picture(width: usize, height: usize) -> Picture {
        let mut buffer = std::ptr::null_mut();
        // SAFETY: `buffer` is a valid place for the result, which is one retain of a new buffer.
        let status = unsafe { CVPixelBufferCreate(None, width, height, FRAME_FORMAT, None, NonNull::from(&mut buffer)) };
        assert_eq!(status, 0, "CVPixelBufferCreate");
        // SAFETY: created just now, and that one retain goes to the result.
        unsafe { CFRetained::from_raw(NonNull::new(buffer).expect("a buffer")) }
    }

    impl Players {
        pub(in crate::library_window) fn opener(self: &Arc<Self>) -> OpenPlayer {
            let players = self.clone();
            Arc::new(move |tracks| {
                players.opened.lock().unwrap().push(tracks.audio.clone());
                if let Some(e) = players.fail.lock().unwrap().clone() {
                    return Err(e);
                }
                players.alive.fetch_add(1, Ordering::SeqCst);
                players.position.store(0, Ordering::SeqCst);
                Ok(Box::new(FakePlayer(players.clone(), tracks.screen.clone())) as Box<dyn Playback>)
            })
        }

        pub fn is_playing(&self) -> bool {
            self.playing.load(Ordering::SeqCst) == 1
        }

        pub fn position(&self) -> i64 {
            self.position.load(Ordering::SeqCst)
        }

        pub fn alive(&self) -> usize {
            self.alive.load(Ordering::SeqCst)
        }

        pub fn opened(&self) -> usize {
            self.opened.lock().unwrap().len()
        }
    }

    struct FakePlayer(Arc<Players>, Option<(PathBuf, i64)>);

    impl Playback for FakePlayer {
        fn has_video(&self) -> bool {
            self.1.is_some()
        }
        fn frame(&self) -> Option<Picture> {
            self.1.as_ref()?;
            self.0.asked_for_pictures.fetch_add(1, Ordering::SeqCst);
            let (width, height) = match *self.0.picture_size.lock().unwrap() {
                (0, _) | (_, 0) => (320, 180),
                size => size,
            };
            self.0.pictures.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).ok().map(|_| a_picture(width, height))
        }
        fn show_video(&self, title: &str) {
            *self.0.shown.lock().unwrap() = self.1.clone();
            *self.0.shown_as.lock().unwrap() = title.to_owned();
        }
        fn play(&self) {
            self.0.playing.store(1, Ordering::SeqCst);
        }
        fn pause(&self) {
            self.0.playing.store(0, Ordering::SeqCst);
        }
        fn seek(&self, ms: i64) {
            self.0.position.store(ms, Ordering::SeqCst);
        }
        fn position_ms(&self) -> i64 {
            self.0.position()
        }
        fn duration_ms(&self) -> i64 {
            DURATION_MS
        }
        fn is_playing(&self) -> bool {
            self.0.is_playing()
        }
        fn set_rate(&self, rate: f32) {
            self.0.rates.lock().unwrap().push(rate);
        }
    }

    impl Drop for FakePlayer {
        fn drop(&mut self) {
            self.pause();
            self.0.alive.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Transcribes every file to "one" and "two" and translates; counts the transcribed files.
    #[derive(Default)]
    pub struct Engines {
        pub files: Arc<AtomicUsize>,
        pub silent: bool,
        pub no_model: bool,
        pub no_translation: bool,
        /// Translators can be made, but every translation fails.
        pub broken_translator: bool,
        /// Runs when a translator is made.
        pub on_translator: Option<Box<dyn Fn() + Send + Sync>>,
        pub translators: AtomicUsize,
    }

    struct CountingStt(FakeStt, Arc<AtomicUsize>);

    impl SttEngine for CountingStt {
        fn prepare(&self, locale: &str, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
            self.0.prepare(locale, progress)
        }
        fn start(&self, locale: &str, rate: u32, channels: u16) -> Result<Box<dyn SttStream>, String> {
            self.0.start(locale, rate, channels)
        }
        fn transcribe_file(&self, path: &Path, locale: &str) -> Result<Vec<SttUpdate>, String> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.transcribe_file(path, locale)
        }
    }

    impl LiveFactory for Engines {
        fn stt(&self) -> Arc<dyn SttEngine> {
            let said = |text: &str, start_s: f64| SttUpdate { is_final: true, text: text.into(), start_s, end_s: start_s + 1.0 };
            let mut stt = FakeStt::new();
            if !self.silent {
                stt = stt.file_result(vec![said("one", 1.0), said("two", 5.0)]);
            }
            if self.no_model {
                stt = stt.fail_prepare("no network");
            }
            Arc::new(CountingStt(stt, self.files.clone()))
        }
        fn translator(&self, _: &str, _: &str) -> Result<Arc<dyn Translator>, String> {
            self.translators.fetch_add(1, Ordering::SeqCst);
            if let Some(f) = &self.on_translator {
                f();
            }
            if self.no_translation {
                return Err("Download Chinese".into());
            }
            Ok(Arc::new(if self.broken_translator { FakeTranslator::failing() } else { FakeTranslator::new() }))
        }
        fn preferred_language(&self) -> String {
            "zh-Hans".into()
        }
    }

    pub fn services(engines: &Arc<Engines>) -> Services {
        Services { live: engines.clone(), settings: Settings::default(), ai: ai(&Arc::default()) }
    }

    pub fn library() -> (tempfile::TempDir, Library) {
        let d = tempfile::tempdir().unwrap();
        let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
        (d, l)
    }

    /// The page as a window of its own.
    pub(in crate::library_window) fn page<'a>(cx: &'a mut TestAppContext, lib: &Library, id: &MeetingId, players: &Arc<Players>) -> (Entity<MeetingView>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let (lib, id, open, handle) = (lib.clone(), id.clone(), players.opener(), window.window_handle());
            let v = cx.new(|cx| MeetingView::new(id, lib, "Inbox".into(), open, handle, cx));
            view = Some(v.clone());
            Root::new(v, window, cx)
        });
        (view.unwrap(), cx)
    }

    /// A meeting with a system track, without languages or segments, like a Plan 1 recording.
    pub fn meeting(l: &Library, status: MeetingStatus) -> MeetingId {
        let id = l
            .create_meeting(NewMeeting { folder: l.inbox(), title: "Sync".into(), started_at: 1_000, audio_preset: AudioPreset::SystemAndMic, video: None })
            .unwrap()
            .id;
        std::fs::write(l.meeting_dir(&id).join("system.caf"), b"audio").unwrap();
        l.add_track(&id, TrackRecord { kind: TrackKind::System, file_name: "system.caf".into(), start_offset_ms: 0, sample_rate: 48_000, channels: 1 })
            .unwrap();
        l.set_status(&id, status).unwrap();
        id
    }

    /// `n` translated sentences, one every 2 s.
    pub fn add_lines(l: &Library, id: &MeetingId, n: i64) {
        l.set_meeting_languages(id, "en-US", Some("zh-Hans")).unwrap();
        for i in 0..n {
            l.add_segment(&Segment {
                speaker: None,
                id: SegmentId::new(),
                meeting: id.clone(),
                track: TrackKind::System,
                start_ms: i * 2000,
                end_ms: i * 2000 + 1000,
                text: format!("line {i}"),
                translation: Some(format!("行 {i}")),
            })
            .unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, Entity, ListOffset, TestAppContext, VisualTestContext, px, size};
    use tmee_ai::AiError;
    use tmee_ai::fake::FakeModel;
    use tmee_model::live::{Segment, SegmentId};
    use tmee_model::{AudioPreset, FolderId, MeetingId, MeetingStatus, TrackKind};
    use tmee_store::{FolderContext, Library, Meeting};

    use super::test_support::*;
    use crate::ai::test_support::{FakeAi, ai};
    use super::super::meeting_jobs::test_support::FakeReview;
    use super::super::meeting_jobs::{About, Note, Services, Work, languages, note, running, set_finishing, set_reviewer, start_review, stop_all};
    use super::super::review_models::{Progress, Whisper};
    use super::super::summary_jobs::test_support::wait;
    use super::{MeetingView, PlayerState, Stretch, language_name, meta_line, reached, recent_names, review_choices, skip, span, started_at_label, stretches, voice_choices};

    fn a_meeting(language: Option<&str>, translate_to: Option<&str>) -> Meeting {
        Meeting {
            id: MeetingId("m".into()),
            folder: FolderId("f".into()),
            title: "Sync".into(),
            started_at: 0,
            ended_at: None,
            duration_ms: Some(48 * 60_000),
            status: MeetingStatus::Ready,
            audio_preset: AudioPreset::SystemAndMic,
            has_video: false,
            language: language.map(Into::into),
            translate_to: translate_to.map(Into::into),
        }
    }

    #[test]
    fn meta_line_with_and_without_translation() {
        let name = |id: &str| match id {
            "en-US" => "English".to_owned(),
            "zh-Hans" => "Chinese, Simplified".to_owned(),
            other => other.to_owned(),
        };
        let when = started_at_label(0);
        assert_eq!(meta_line(&a_meeting(Some("en-US"), Some("zh-Hans")), name), format!("{when} · 48 min · English → Chinese, Simplified"));
        assert_eq!(meta_line(&a_meeting(Some("en-US"), None), name), format!("{when} · 48 min · English"));
        // Recorded before languages existed.
        assert_eq!(meta_line(&a_meeting(None, None), name), format!("{when} · 48 min"));
    }

    #[test]
    fn the_icons_of_the_skip_buttons_and_of_the_video_come_with_the_app() {
        use gpui_kit::AssetSource as _;
        for path in super::SKIP_ICONS.into_iter().chain([super::POP_OUT_ICON]) {
            // What `main` gives the app to draw icons from.
            assert!(gpui_kit::assets::Assets.load(path).is_ok_and(|icon| icon.is_some()), "{path} is missing");
        }
    }

    #[test]
    fn skip_clamps_to_bounds() {
        assert_eq!(skip(30_000, 10_000, 60_000), 40_000);
        assert_eq!(skip(30_000, -10_000, 60_000), 20_000);
        assert_eq!(skip(4_000, -10_000, 60_000), 0);
        assert_eq!(skip(55_000, 10_000, 60_000), 60_000);
        assert_eq!(skip(0, 10_000, 0), 0);
    }

    #[test]
    fn languages_have_english_names_without_region() {
        assert_eq!(language_name("en-US"), "English");
        assert_eq!(language_name("zh-Hans"), "Chinese, Simplified");
        assert_eq!(language_name("zh_Hant_TW"), "Chinese, Traditional");
        assert_eq!(language_name("ja"), "Japanese");
    }

    #[test]
    fn translation_keeps_the_meetings_own_target() {
        let engines = Arc::new(Engines::default());
        let mut s = services(&engines);
        let langs = |m: &Meeting, s: &Services| {
            let (from, to) = languages(m, s);
            (from, to.unwrap_or_default())
        };
        assert_eq!(langs(&a_meeting(None, None), &s), ("en-US".into(), "zh-Hans".into()));
        assert_eq!(langs(&a_meeting(Some("ja-JP"), Some("fr")), &s), ("ja-JP".into(), "fr".into()));
        assert_eq!(langs(&a_meeting(Some("zh-CN"), None), &s), ("zh-CN".into(), String::new()));
        s.settings.translation_enabled = false;
        assert_eq!(langs(&a_meeting(Some("ja-JP"), Some("fr")), &s), ("ja-JP".into(), String::new()));
    }

    fn reload(view: &Entity<MeetingView>, cx: &mut VisualTestContext) {
        view.update(cx, |v, cx| v.reload("Inbox".into(), cx));
        cx.run_until_parked();
    }

    fn texts(view: &Entity<MeetingView>, cx: &mut VisualTestContext) -> Vec<(String, Option<String>)> {
        view.read_with(cx, |v, _| v.model.lines().iter().map(|l| (l.text.clone(), l.translation.clone())).collect())
    }

    #[gpui_kit::test]
    fn transcribing_fills_the_page_and_translates(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let engines = Arc::new(Engines::default());
        cx.update(|cx| cx.set_global(services(&engines)));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        assert!(texts(&view, cx).is_empty());
        assert_eq!(engines.files.load(Ordering::SeqCst), 0, "only on request");

        view.update(cx, |v, cx| v.transcribe(cx));
        assert_eq!(cx.update(|_, cx| running(&id, cx)), Some(Work::Preparing));
        // Asking again, here or on a new page of the same meeting, starts nothing.
        view.update(cx, |v, cx| v.transcribe(cx));
        let again = cx.update(|window, cx| {
            let handle = window.window_handle();
            cx.new(|cx| MeetingView::new(id.clone(), lib.clone(), "Inbox".into(), Arc::<Players>::default().opener(), handle, cx))
        });
        again.update(cx, |v, cx| v.transcribe(cx));
        cx.run_until_parked();

        assert_eq!(engines.files.load(Ordering::SeqCst), 1);
        let expected = [("one".to_owned(), Some("[zh] one".to_owned())), ("two".to_owned(), Some("[zh] two".to_owned()))];
        assert_eq!(texts(&view, cx), expected);
        assert_eq!(texts(&again, cx), expected);
        let m = lib.meeting(&id).unwrap();
        assert_eq!((m.language.as_deref(), m.translate_to.as_deref()), (Some("en-US"), Some("zh-Hans")));
        assert_eq!(cx.update(|_, cx| running(&id, cx)), None);
        let json = std::fs::read_to_string(lib.meeting_dir(&id).join("transcript.json")).unwrap();
        assert!(json.contains("[zh] two"));
    }

    #[gpui_kit::test]
    fn transcription_goes_on_after_the_page_is_left(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let engines = Arc::new(Engines::default());
        cx.update(|cx| cx.set_global(services(&engines)));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        view.update(cx, |v, cx| v.transcribe(cx));
        drop(view);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert_eq!(lib.segments(&id).unwrap().len(), 2);
    }

    #[gpui_kit::test]
    fn failures_and_silence_are_explained(cx: &mut TestAppContext) {
        for (engines, expected) in [
            (Engines { no_model: true, ..Default::default() }, "Couldn't transcribe this recording: no network"),
            (Engines { silent: true, ..Default::default() }, "No speech was found in this recording."),
        ] {
            let (_d, lib) = library();
            let id = meeting(&lib, MeetingStatus::Ready);
            cx.update(|cx| cx.set_global(services(&Arc::new(engines))));
            let (view, cx) = page(cx, &lib, &id, &Arc::default());
            view.update(cx, |v, cx| v.transcribe(cx));
            cx.run_until_parked();
            assert_eq!(cx.update(|_, cx| note(&id, cx)).map(|n| n.text), Some(expected.to_owned()));
            assert_eq!(cx.update(|_, cx| running(&id, cx)), None, "it can be tried again");
        }
    }

    #[gpui_kit::test]
    fn missing_translations_are_filled_once_per_visit(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 2);
        let mut segs = lib.segments(&id).unwrap();
        segs[1].translation = None;
        lib.replace_segments(&id, &segs).unwrap();

        // The language is not downloaded: said once, not retried by reloads.
        let engines = Arc::new(Engines { no_translation: true, ..Default::default() });
        cx.update(|cx| cx.set_global(services(&engines)));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        reload(&view, cx);
        assert_eq!(engines.translators.load(Ordering::SeqCst), 1);
        assert_eq!(cx.update(|_, cx| note(&id, cx)), Some(Note { text: "Download Chinese".into(), about: About::TranslationLanguage }));

        // The next visit tries again.
        cx.update(|_, cx| cx.set_global(services(&Arc::default())));
        let next = cx.update(|window, cx| {
            let handle = window.window_handle();
            cx.new(|cx| MeetingView::new(id.clone(), lib.clone(), "Inbox".into(), Arc::<Players>::default().opener(), handle, cx))
        });
        cx.run_until_parked();
        assert_eq!(texts(&next, cx)[1].1.as_deref(), Some("[zh] line 1"));
        assert_eq!(cx.update(|_, cx| note(&id, cx)), None);
    }

    /// The second line lost its translation.
    fn untranslate(lib: &Library, id: &MeetingId) {
        let mut segs = lib.segments(id).unwrap();
        segs[1].translation = None;
        lib.replace_segments(id, &segs).unwrap();
    }

    #[gpui_kit::test]
    fn nothing_is_transcribed_while_the_live_transcript_finishes(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let engines = Arc::new(Engines::default());
        cx.update(|cx| {
            cx.set_global(services(&engines));
            set_finishing(vec![id.clone()], cx);
        });
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        view.update(cx, |v, cx| {
            assert!(v.busy(cx));
            v.transcribe(cx);
        });
        cx.run_until_parked();
        assert_eq!(engines.files.load(Ordering::SeqCst), 0);
        // The files are final already.
        assert_eq!(players.opened(), 1);

        cx.update(|_, cx| set_finishing(Vec::new(), cx));
        view.update(cx, |v, cx| {
            assert!(!v.busy(cx));
            v.transcribe(cx);
        });
        cx.run_until_parked();
        assert_eq!(texts(&view, cx).len(), 2);
    }

    #[gpui_kit::test]
    fn missing_translations_wait_for_the_live_transcript(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 2);
        untranslate(&lib, &id);
        let engines = Arc::new(Engines::default());
        cx.update(|cx| {
            cx.set_global(services(&engines));
            set_finishing(vec![id.clone()], cx);
        });
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        assert_eq!(texts(&view, cx).len(), 2, "existing lines show");
        assert_eq!(engines.translators.load(Ordering::SeqCst), 0);
        // Finished with a gap left: now the page fills it, without another reload.
        cx.update(|_, cx| set_finishing(Vec::new(), cx));
        cx.run_until_parked();
        assert_eq!(texts(&view, cx)[1].1.as_deref(), Some("[zh] line 1"));
    }

    #[gpui_kit::test]
    fn nothing_filled_is_a_failure_only_if_lines_are_still_untranslated(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, other) = (meeting(&lib, MeetingStatus::Ready), meeting(&lib, MeetingStatus::Ready));
        for m in [&id, &other] {
            add_lines(&lib, m, 2);
            untranslate(&lib, m);
        }
        // Someone else fills the gap first.
        let (l, i) = (lib.clone(), id.clone());
        let fill = move || l.set_translation(&l.segments(&i).unwrap()[1].id, "行").unwrap();
        cx.update(|cx| cx.set_global(services(&Arc::new(Engines { on_translator: Some(Box::new(fill)), ..Default::default() }))));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        assert_eq!(texts(&view, cx)[1].1.as_deref(), Some("行"));
        assert_eq!(cx.update(|_, cx| note(&id, cx)), None);

        cx.update(|_, cx| cx.set_global(services(&Arc::new(Engines { broken_translator: true, ..Default::default() }))));
        let (_view, cx) = page(cx, &lib, &other, &Arc::default());
        assert_eq!(cx.update(|_, cx| note(&other, cx)).map(|n| n.text), Some("Couldn't translate this transcript.".to_owned()));
    }

    /// Services whose provider for translation is this model.
    fn translating(engines: &Arc<Engines>, model: Result<Arc<FakeModel>, AiError>) -> Services {
        let backend = Arc::new(FakeAi::default());
        backend.next.lock().unwrap().push(model);
        let provider = tmee_ai::presets().into_iter().find(|p| p.id == "ollama").unwrap();
        let mut s = Services { ai: ai(&backend), ..services(engines) };
        s.settings.ai.translation_provider = Some(provider.id.clone());
        s.settings.ai.providers = vec![provider];
        s
    }

    #[gpui_kit::test]
    fn the_chosen_provider_fills_in_missing_translations(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 2);
        untranslate(&lib, &id);
        lib.set_folder_context(&lib.inbox(), &FolderContext { brief: String::new(), glossary: "Priya: data lead".into(), template: None }).unwrap();
        let engines = Arc::new(Engines::default());
        let model = Arc::new(FakeModel::answering(&["第一行"]));
        cx.update(|cx| cx.set_global(translating(&engines, Ok(model.clone()))));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        assert_eq!(texts(&view, cx)[1].1.as_deref(), Some("第一行"));
        assert_eq!(engines.translators.load(Ordering::SeqCst), 0, "macOS does not translate as well");
        let sent = model.requests.lock().unwrap()[0].user.clone();
        assert!(sent.contains("Priya: data lead") && sent.ends_with("<text>\nline 1\n</text>\n"), "{sent}");
        assert_eq!(cx.update(|_, cx| note(&id, cx)), None);
    }

    /// What is wrong with the provider is fixed in Tmee's settings, not in those of macOS.
    #[gpui_kit::test]
    fn a_provider_that_cannot_translate_says_why(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (unset, refused) = (meeting(&lib, MeetingStatus::Ready), meeting(&lib, MeetingStatus::Ready));
        for m in [&unset, &refused] {
            add_lines(&lib, m, 2);
            untranslate(&lib, m);
        }
        let engines = Arc::new(Engines::default());
        let no_key = AiError::NotConfigured("Add an API key for Ollama in Settings.".into());
        cx.update(|cx| cx.set_global(translating(&engines, Err(no_key))));
        let (_view, cx) = page(cx, &lib, &unset, &Arc::default());
        let expected = Note { text: "Add an API key for Ollama in Settings.".into(), about: About::TranslationProvider };
        assert_eq!(cx.update(|_, cx| note(&unset, cx)), Some(expected));

        let wrong_key = AiError::Auth("Ollama didn't accept the API key.".into());
        let model = Arc::new(FakeModel::answering(&[]).failing(wrong_key));
        cx.update(|_, cx| cx.set_global(translating(&engines, Ok(model))));
        let (_view, cx) = page(cx, &lib, &refused, &Arc::default());
        let expected = Note { text: "Ollama didn't accept the API key.".into(), about: About::TranslationProvider };
        assert_eq!(cx.update(|_, cx| note(&refused, cx)), Some(expected));
        assert_eq!(engines.translators.load(Ordering::SeqCst), 0);
    }

    #[gpui_kit::test]
    fn a_stale_translation_note_goes_away(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (filled, off) = (meeting(&lib, MeetingStatus::Ready), meeting(&lib, MeetingStatus::Ready));
        let engines = Arc::new(Engines { no_translation: true, ..Default::default() });
        for id in [&filled, &off] {
            add_lines(&lib, id, 2);
            untranslate(&lib, id);
            cx.update(|cx| cx.set_global(services(&engines)));
            let (view, cx) = page(cx, &lib, id, &Arc::default());
            assert!(cx.update(|_, cx| note(id, cx)).is_some());
            if *id == filled {
                lib.set_translation(&lib.segments(id).unwrap()[1].id, "行").unwrap();
                reload(&view, cx);
            } else {
                let mut s = services(&engines);
                s.settings.translation_enabled = false;
                cx.update(|_, cx| cx.set_global(s));
                cx.run_until_parked();
            }
            assert_eq!(cx.update(|_, cx| note(id, cx)), None);
        }
    }

    #[gpui_kit::test]
    fn a_missing_model_does_not_fix_the_language(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        cx.update(|cx| cx.set_global(services(&Arc::new(Engines { no_model: true, ..Default::default() }))));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        view.update(cx, |v, cx| v.transcribe(cx));
        cx.run_until_parked();
        assert_eq!(lib.meeting(&id).unwrap().language, None);
    }

    #[gpui_kit::test]
    fn the_chosen_rate_survives_a_reopen(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        view.update(cx, |v, cx| v.set_rate(1.5, cx));
        assert_eq!(*players.rates.lock().unwrap(), [1.0, 1.5]);
        lib.update_track_file(&id, TrackKind::System, "system.m4a").unwrap();
        reload(&view, cx);
        assert_eq!(players.opened(), 2);
        assert_eq!(*players.rates.lock().unwrap(), [1.0, 1.5, 1.5]);
    }

    #[gpui_kit::test]
    fn a_meeting_being_saved_opens_its_player_once_ready(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Finalizing);
        let engines = Arc::new(Engines::default());
        cx.update(|cx| cx.set_global(services(&engines)));
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        view.update(cx, |v, cx| v.transcribe(cx));
        cx.run_until_parked();
        assert_eq!((players.opened(), engines.files.load(Ordering::SeqCst)), (0, 0));

        let dir = lib.meeting_dir(&id);
        std::fs::rename(dir.join("system.caf"), dir.join("system.m4a")).unwrap();
        lib.update_track_file(&id, TrackKind::System, "system.m4a").unwrap();
        lib.set_status(&id, MeetingStatus::Ready).unwrap();
        reload(&view, cx);
        assert_eq!(*players.opened.lock().unwrap(), [vec![(dir.join("system.m4a"), 0)]]);
        // Reloading again keeps the open player.
        reload(&view, cx);
        assert_eq!((players.opened(), players.alive()), (1, 1));
    }

    /// A saved meeting with a screen recording, on a page that is 1000 wide and 700 high.
    fn with_video<'a>(cx: &'a mut TestAppContext, lib: &Library, players: &Arc<Players>) -> (MeetingId, Entity<MeetingView>, &'a mut VisualTestContext) {
        let id = meeting(lib, MeetingStatus::Ready);
        add_lines(lib, &id, 3);
        let screen = tmee_store::TrackRecord { kind: TrackKind::Screen, file_name: "screen.mp4".into(), start_offset_ms: 375, sample_rate: 0, channels: 0 };
        lib.add_track(&id, screen).unwrap();
        let (view, cx) = page(cx, lib, &id, players);
        cx.simulate_resize(size(px(1000.0), px(700.0)));
        cx.run_until_parked();
        (id, view, cx)
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not shown"));
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_screen_recording_is_shown_above_the_transcript(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (id, view, cx) = with_video(cx, &lib, &players);
        // Opened with the screen recording at its offset.
        assert_eq!(players.opened(), 1);
        let (video, transcript) = (cx.debug_bounds("video").expect("the video"), cx.debug_bounds("transcript").unwrap());
        assert_eq!((video.left(), video.right(), video.bottom()), (transcript.left(), transcript.right(), transcript.top()));
        // No picture yet: the room of a screen, no higher than its share of the window, in the
        // middle of the row.
        view.read_with(cx, |v, _| assert!(v.picture.is_none()));
        let screen = cx.debug_bounds("video-picture").unwrap();
        assert_eq!((video.size.height, screen.size.height), (px(700.0 * 0.45), px(700.0 * 0.45)), "as wide as the page it would be higher");
        assert!((screen.size.width - screen.size.height * 16.0 / 9.0).abs() < px(1.0), "{screen:?}");
        assert!((screen.center().x - video.center().x).abs() < px(1.0), "{screen:?} in {video:?}");

        // A higher window leaves the height to the pictures: 4 by 3 here. It is wide enough for
        // the summary beside the transcript, and the video is above the transcript there too.
        *players.picture_size.lock().unwrap() = (400, 300);
        players.pictures.store(1, Ordering::SeqCst);
        cx.simulate_resize(size(px(1500.0), px(2400.0)));
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert!(v.picture.is_some()));
        assert!(cx.debug_bounds("page-tabs").is_none(), "a wide page");
        let (video, screen, transcript) = (cx.debug_bounds("video").unwrap(), cx.debug_bounds("video-picture").unwrap(), cx.debug_bounds("transcript").unwrap());
        assert_eq!(video, screen, "as wide as the page");
        assert!((video.size.height - video.size.width * 0.75).abs() < px(1.0), "{video:?}");
        assert_eq!((video.left(), video.right(), video.bottom()), (transcript.left(), transcript.right(), transcript.top()));
        assert!(video.right() < px(1500.0), "the summary is beside both");
        // The picture stays when there is no new one.
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert!(v.picture.is_some()));

        // Its player is gone (the files are written again): so is what it showed.
        lib.set_status(&id, MeetingStatus::Finalizing).unwrap();
        reload(&view, cx);
        assert!(cx.debug_bounds("video").is_none());
        view.read_with(cx, |v, _| assert!(v.picture.is_none() && v.frames.is_none()));

        // A meeting without one has no video and is not asked for pictures.
        let asked = players.asked_for_pictures.load(Ordering::SeqCst);
        let plain = meeting(&lib, MeetingStatus::Ready);
        let (view, cx) = page(cx, &lib, &plain, &players);
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(cx.debug_bounds("video").is_none() && cx.debug_bounds("show-video").is_none());
        view.read_with(cx, |v, _| assert!(v.frames.is_none() && v.picture.is_none()));
        let _ = (id, asked);
    }

    #[gpui_kit::test]
    fn the_video_can_be_hidden_and_stays_hidden_for_the_next_meeting(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (_, view, cx) = with_video(cx, &lib, &players);
        let asked = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_millis(1000));
            cx.run_until_parked();
            players.asked_for_pictures.swap(0, Ordering::SeqCst)
        };
        assert!(asked(cx) >= 9, "asked for pictures while it is shown");

        click("show-video", cx);
        assert!(cx.debug_bounds("video").is_none());
        assert_eq!(asked(cx), 0, "nobody looks at them");
        view.read_with(cx, |v, _| assert!(v.frames.is_none(), "and nothing waits for them"));
        // Hidden, the recording still plays: its sound is what most of it is.
        view.update_in(cx, |v, window, cx| v.toggle(window, cx));
        assert!(players.is_playing());
        view.update_in(cx, |v, window, cx| v.toggle(window, cx));

        // Another meeting with a screen recording: hidden as well, until it is shown again.
        let (_, other, cx) = with_video(cx, &lib, &players);
        assert!(cx.debug_bounds("video").is_none() && cx.debug_bounds("show-video").is_some());
        assert_eq!(asked(cx), 0);
        click("show-video", cx);
        assert!(cx.debug_bounds("video").is_some());
        assert!(asked(cx) >= 9);
        let _ = (view, other);
    }

    #[gpui_kit::test]
    fn pictures_are_asked_for_as_often_as_the_video_moves(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (_, view, cx) = with_video(cx, &lib, &players);
        let in_a_second = |cx: &mut VisualTestContext| {
            players.asked_for_pictures.store(0, Ordering::SeqCst);
            cx.executor().advance_clock(Duration::from_millis(1000));
            cx.run_until_parked();
            players.asked_for_pictures.load(Ordering::SeqCst)
        };
        // Paused: a seek brings one picture, which need not be there at once.
        let paused = in_a_second(cx);
        assert!((9..=11).contains(&paused), "{paused}");
        // Playing: about thirty a second.
        click("video", cx);
        assert!(players.is_playing(), "a click on the video plays");
        let playing = in_a_second(cx);
        assert!((28..=32).contains(&playing), "{playing}");
        click("video", cx);
        assert!(!players.is_playing(), "and another one pauses");

        // Left, the page asks for nothing and waits for nothing.
        view.update(cx, |v, _| v.stop());
        assert_eq!(in_a_second(cx), 0);
        view.read_with(cx, |v, _| assert!(v.frames.is_none()));
    }

    #[gpui_kit::test]
    fn the_video_opens_in_a_window_of_its_own_called_after_the_meeting(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (id, view, cx) = with_video(cx, &lib, &players);
        assert_eq!(*players.shown.lock().unwrap(), None);
        click("pop-out-video", cx);
        assert_eq!(*players.shown.lock().unwrap(), Some((lib.meeting_dir(&id).join("screen.mp4"), 375)));
        assert_eq!(*players.shown_as.lock().unwrap(), "Sync — Screen recording");
        assert!(!players.is_playing(), "that was no click on the video under the button");
        // The window is called after the meeting, also after that was renamed.
        lib.rename_meeting(&id, "Atlas weekly").unwrap();
        reload(&view, cx);
        click("pop-out-video", cx);
        assert_eq!(*players.shown_as.lock().unwrap(), "Atlas weekly — Screen recording");
    }

    #[gpui_kit::test]
    fn a_narrow_page_shows_the_video_with_the_transcript_only(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (_, view, cx) = with_video(cx, &lib, &players);
        cx.simulate_resize(size(px(700.0), px(700.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("video").is_some() && cx.debug_bounds("transcript").is_some());
        let asked = |cx: &mut VisualTestContext| {
            players.asked_for_pictures.store(0, Ordering::SeqCst);
            cx.executor().advance_clock(Duration::from_millis(1000));
            cx.run_until_parked();
            players.asked_for_pictures.load(Ordering::SeqCst)
        };
        assert!(asked(cx) >= 9);
        // The summary's tab: neither of the two, and the pictures stay with the player.
        players.pictures.store(1, Ordering::SeqCst);
        view.update(cx, |v, cx| {
            v.side_tab = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("video").is_none() && cx.debug_bounds("transcript").is_none());
        assert_eq!((asked(cx), players.pictures.load(Ordering::SeqCst)), (0, 1));
        // Back at the transcript, the one that waited is drawn.
        view.update(cx, |v, cx| {
            v.side_tab = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(asked(cx) >= 9 && players.pictures.load(Ordering::SeqCst) == 0);
        view.read_with(cx, |v, _| assert!(v.picture.is_some()));
    }

    fn said(track: TrackKind, speaker: Option<(i64, &str)>, start_ms: i64, end_ms: i64) -> Segment {
        let speaker = speaker.map(|(cluster, name)| tmee_model::live::Speaker { cluster, name: name.into() });
        Segment { speaker, id: SegmentId::new(), meeting: MeetingId::new(), track, start_ms, end_ms, text: "…".into(), translation: None }
    }

    fn talk(segments: &[Segment]) -> Vec<(i64, i64, String)> {
        stretches(segments, AudioPreset::SystemAndMic).into_iter().map(|s| (s.start_ms, s.end_ms, s.speaker.to_string())).collect()
    }

    #[test]
    fn talk_of_one_speaker_is_one_stretch_until_somebody_else_talks_or_a_pause_is_long() {
        use TrackKind::{Mic, System};
        assert_eq!(talk(&[]), []);
        let priya = Some((1, "Priya"));
        let lines = [
            said(System, priya, 0, 4_000),
            // A breath: the same talk. The pause that is exactly as long as a breath may be, too.
            said(System, priya, 4_500, 9_000),
            said(System, priya, 11_000, 12_000),
            // One millisecond more is a pause.
            said(System, priya, 14_001, 15_000),
            // Somebody else, at once.
            said(System, Some((2, "Tom")), 15_000, 16_000),
            // Without a name a line is its track's.
            said(Mic, None, 16_500, 18_000),
            said(System, None, 18_000, 19_000),
        ];
        assert_eq!(
            talk(&lines),
            [(0, 12_000, "Priya".into()), (14_001, 15_000, "Priya".into()), (15_000, 16_000, "Tom".into()), (16_500, 18_000, "Me".into()), (18_000, 19_000, "Others".into())]
        );
    }

    #[test]
    fn talk_into_somebody_elses_talk_lies_on_top_of_it() {
        use TrackKind::{Mic, System};
        // Stored in another order than they were said, with a line that has no length and one
        // that lies inside the stretch before it.
        let lines = [said(System, None, 10_000, 20_000), said(Mic, None, 4_000, 5_000), said(System, None, 0, 10_000), said(Mic, None, 6_000, 6_000), said(System, None, 2_000, 3_000)];
        assert_eq!(talk(&lines), [(0, 10_000, "Others".into()), (4_000, 5_000, "Me".into()), (10_000, 20_000, "Others".into())]);
        // The room's one microphone is the room.
        let room = stretches(&lines[1..2], AudioPreset::MicOnly);
        assert_eq!(room[0].speaker, "Room");
    }

    #[test]
    fn a_stretch_is_drawn_where_it_lies_on_the_recording() {
        let stretch = |start_ms, end_ms| Stretch { start_ms, end_ms, speaker: "Me".into() };
        assert_eq!(span(&stretch(25_000, 50_000), 100_000), Some((0.25, 0.5)));
        // What the transcript has beyond the recording is not drawn beyond the slider.
        assert_eq!(span(&stretch(-5_000, 150_000), 100_000), Some((0.0, 1.0)));
        assert_eq!(span(&stretch(100_000, 120_000), 100_000), None);
        assert_eq!(span(&stretch(-3_000, 0), 100_000), None);
        // Nothing is known of the length before the player is open.
        assert_eq!(span(&stretch(0, 1_000), 0), None);
    }

    #[gpui_kit::test]
    fn the_band_of_who_talks_lies_under_the_slider_once_there_is_talk_to_show(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        assert!(cx.debug_bounds("talk-band").is_none(), "nothing was said");
        add_lines(&lib, &id, 3);
        reload(&view, cx);
        let (band, slider) = (cx.debug_bounds("talk-band").expect("a band"), cx.debug_bounds("playback-slider").unwrap());
        // As wide as the slider, so that a stretch lies where the thumb is when it is heard.
        assert_eq!((band.left(), band.right(), band.bottom()), (slider.left(), slider.right(), slider.bottom()));
        assert_eq!(band.size.height, px(3.0));
        view.read_with(cx, |v, _| assert_eq!(v.talk.len(), 1, "three sentences of the others, a second apart"));

        // Not while there is nothing to play it with: the slider waits, and so does the band.
        lib.set_status(&id, MeetingStatus::Finalizing).unwrap();
        reload(&view, cx);
        assert!(cx.debug_bounds("playback-slider").is_some() && cx.debug_bounds("talk-band").is_none());
    }

    #[gpui_kit::test]
    fn swapped_files_reopen_at_the_same_place(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Recovered);
        add_lines(&lib, &id, 5);
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        cx.update(|window, cx| view.update(cx, |v, cx| v.play_from(3, window, cx)));
        assert_eq!((players.is_playing(), players.position()), (true, 6000));

        let dir = lib.meeting_dir(&id);
        std::fs::rename(dir.join("system.caf"), dir.join("system.m4a")).unwrap();
        lib.update_track_file(&id, TrackKind::System, "system.m4a").unwrap();
        view.update(cx, |v, cx| v.reload("Inbox".into(), cx));
        cx.run_until_parked();
        assert_eq!((players.opened(), players.alive()), (2, 1));
        assert_eq!((players.is_playing(), players.position()), (true, 6000));
    }

    #[gpui_kit::test]
    fn a_late_player_is_dropped_with_its_page(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Finalizing);
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        lib.set_status(&id, MeetingStatus::Ready).unwrap();
        view.update(cx, |v, cx| {
            v.reload("Inbox".into(), cx);
            v.stop();
        });
        cx.run_until_parked();
        assert_eq!(players.alive(), 0);
        assert!(!players.is_playing());
    }

    #[gpui_kit::test]
    fn a_player_that_cannot_open_says_so(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        *players.fail.lock().unwrap() = Some("bad file".into());
        let (view, cx) = page(cx, &lib, &id, &players);
        view.read_with(cx, |v, _| assert!(matches!(&v.player, PlayerState::Failed(e) if e == "bad file")));
        reload(&view, cx);
        assert_eq!(players.opened(), 1);

        *players.fail.lock().unwrap() = None;
        let retry = cx.debug_bounds("retry-player").expect("drawn");
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert!(matches!(v.player, PlayerState::Ready(_))));
    }

    /// The disk with the recordings is not connected; with it, the same page plays.
    #[gpui_kit::test]
    fn a_recording_whose_folder_is_away_says_so(cx: &mut TestAppContext) {
        let (d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        *players.fail.lock().unwrap() = Some("bad file".into());
        let (root, unplugged) = (lib.media_root(), d.path().join("unplugged"));
        std::fs::rename(&root, &unplugged).unwrap();
        let (view, cx) = page(cx, &lib, &id, &players);
        view.read_with(cx, |v, _| assert!(matches!(&v.player, PlayerState::Away(why) if why.contains("Connect its disk") && !why.contains("bad file"))));
        assert!(cx.debug_bounds("no-player").is_some());

        std::fs::rename(&unplugged, &root).unwrap();
        *players.fail.lock().unwrap() = None;
        let retry = cx.debug_bounds("retry-player").expect("drawn");
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert!(matches!(v.player, PlayerState::Ready(_))));
    }

    /// The files were swapped since the page read them.
    #[gpui_kit::test]
    fn trying_again_opens_the_current_files(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        *players.fail.lock().unwrap() = Some("no such file".into());
        let (view, cx) = page(cx, &lib, &id, &players);
        lib.update_track_file(&id, TrackKind::System, "system.m4a").unwrap();
        *players.fail.lock().unwrap() = None;
        let retry = cx.debug_bounds("retry-player").expect("drawn");
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(players.opened.lock().unwrap()[1..], [vec![(lib.meeting_dir(&id).join("system.m4a"), 0)]]);
        view.read_with(cx, |v, _| assert!(matches!(v.player, PlayerState::Ready(_))));
    }

    /// Clicks "Transcribe again"; `true` when it asks.
    #[gpui_kit::test]
    fn renamed_voice_updates_every_line_in_the_page(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 2);
        let mut lines = lib.segments(&id).unwrap();
        for s in &mut lines {
            s.speaker = Some(tmee_model::live::Speaker { cluster: 1, name: "Speaker 1".into() });
        }
        lib.replace_segments(&id, &lines).unwrap();
        let (page, cx) = page(cx, &lib, &id, &Arc::default());
        cx.update(|w, cx| page.update(cx, |v, cx| v.rename_voice(1, "Alice", w, cx)));
        cx.run_until_parked();
        let save = cx.debug_bounds("save-speaker").expect("rename dialog");
        cx.simulate_click(save.center(), Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| assert!(page.read(cx).model.lines().iter().all(|l| l.speaker == "Alice")));

        // Typed over the name that is selected, and Enter instead of the button.
        cx.update(|w, cx| page.update(cx, |v, cx| v.rename_voice(1, "Alice", w, cx)));
        cx.run_until_parked();
        cx.simulate_input("Priya");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("save-speaker").is_none(), "the dialog is done with");
        cx.update(|_, cx| assert!(page.read(cx).model.lines().iter().all(|l| l.speaker == "Priya")));
        // Escape gives nothing a name.
        cx.update(|w, cx| page.update(cx, |v, cx| v.rename_voice(1, "Priya", w, cx)));
        cx.run_until_parked();
        cx.simulate_input("Nobody");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(page.read(cx).model.lines().iter().all(|l| l.speaker == "Priya")));
    }

    #[test]
    fn a_name_nobody_gave_is_not_a_recent_name_in_any_language() {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 3);
        let mut lines = lib.segments(&id).unwrap();
        // The first two were told apart while Tmee spoke Chinese and English; the third was named.
        for (i, name) in ["说话人 1", "Speaker 2", "Jane"].into_iter().enumerate() {
            lines[i].speaker = Some(tmee_model::live::Speaker { cluster: i as i64 + 1, name: name.into() });
        }
        lib.replace_segments(&id, &lines).unwrap();
        assert_eq!(recent_names(&lib), ["Jane"]);
    }

    /// A meeting whose speakers were told apart: one line of each, who sound like `voices`.
    fn told_apart(lib: &Library, voices: &[[f32; 2]]) -> MeetingId {
        let id = meeting(lib, MeetingStatus::Ready);
        add_lines(lib, &id, voices.len() as i64);
        let before = lib.segments(&id).unwrap();
        let mut after = before.clone();
        let mut prints = Vec::new();
        for (i, (line, voice)) in after.iter_mut().zip(voices).enumerate() {
            let cluster = i as i64 + 1;
            line.speaker = Some(tmee_model::live::Speaker { cluster, name: format!("Speaker {cluster}") });
            prints.push(tmee_store::Voiceprint { cluster, name: None, model: "voices-1".into(), embedding: voice.to_vec() });
        }
        lib.save_speakers(&id, &before, &after, &prints).unwrap();
        id
    }

    #[gpui_kit::test]
    fn a_speaker_who_sounds_like_somebody_is_offered_that_name(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let earlier = told_apart(&lib, &[[1.0, 0.0], [0.0, 1.0]]);
        lib.rename_speaker(&earlier, 1, "Priya").unwrap();
        // The first speaker of this meeting sounds like nobody who has a name, the second like Priya.
        let id = told_apart(&lib, &[[0.1, 0.9], [0.9, 0.2]]);
        let (page, cx) = page(cx, &lib, &id, &Arc::default());
        let choices = cx.update(|_, cx| {
            let v = page.read(cx);
            voice_choices(&v.names, &v.suggested)
        });
        let labels: Vec<_> = choices.iter().map(|c| (c.label.as_str(), c.cluster, c.name.as_str(), c.ask)).collect();
        assert_eq!(labels, [("Rename Speaker 2 to Priya (similar voice)", 2, "Priya", false), ("Rename Speaker 1…", 1, "Speaker 1", true), ("Rename Speaker 2…", 2, "Speaker 2", true)]);

        // The dialog offers the name as well; it is given when it is saved, not before.
        cx.update(|w, cx| page.update(cx, |v, cx| v.rename_voice(2, "Speaker 2", w, cx)));
        cx.run_until_parked();
        let offered = cx.debug_bounds("sounds-like").expect("the name of the voice");
        assert!(cx.debug_bounds("recent-names").is_none(), "Priya is the only recent name, and is offered above");
        cx.simulate_click(offered.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(lib.segments(&id).unwrap()[1].speaker.as_ref().unwrap().name, "Speaker 2");
        let save = cx.debug_bounds("save-speaker").expect("rename dialog");
        cx.simulate_click(save.center(), Default::default());
        cx.run_until_parked();
        let names: Vec<_> = lib.segments(&id).unwrap().into_iter().map(|s| s.speaker.unwrap().name).collect();
        assert_eq!(names, ["Speaker 1", "Priya"]);
        cx.update(|_, cx| assert!(page.read(cx).suggested.is_empty(), "nobody else is offered the name"));

        // Nobody who has no name sounds like anybody: only new names are asked for.
        cx.update(|w, cx| page.update(cx, |v, cx| v.rename_voice(1, "Speaker 1", w, cx)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("sounds-like").is_none() && cx.debug_bounds("save-speaker").is_some());
        assert!(cx.debug_bounds("recent-names").is_some(), "Priya as a name that was used");
    }

    #[gpui_kit::test]
    fn the_name_of_a_similar_voice_is_given_with_one_click(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let earlier = told_apart(&lib, &[[1.0, 0.0]]);
        lib.rename_speaker(&earlier, 1, "Priya").unwrap();
        let id = told_apart(&lib, &[[0.9, 0.2]]);
        let (page, cx) = page(cx, &lib, &id, &Arc::default());
        // As a click on "Rename Speaker 1 to Priya (similar voice)": nothing is asked.
        let choice = cx.update(|_, cx| voice_choices(&page.read(cx).names, &page.read(cx).suggested).remove(0));
        assert!(!choice.ask);
        cx.update(|w, cx| page.update(cx, |v, cx| v.choose_voice(choice.cluster, &choice.name, choice.ask, w, cx)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("save-speaker").is_none());
        cx.update(|_, cx| {
            let v = page.read(cx);
            assert!(v.model.lines().iter().all(|l| l.speaker == "Priya"));
            assert_eq!(voice_choices(&v.names, &v.suggested).iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Rename Priya…"]);
        });
        // The earlier meeting has a second voice of that name to be recognised by.
        assert_eq!(lib.known_voices(&earlier).unwrap().iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["Priya"]);
        // "Rename Priya…" asks for the name first.
        let choice = cx.update(|_, cx| voice_choices(&page.read(cx).names, &page.read(cx).suggested).remove(0));
        assert!(choice.ask);
        cx.update(|w, cx| page.update(cx, |v, cx| v.choose_voice(choice.cluster, &choice.name, choice.ask, w, cx)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("save-speaker").is_some());
    }

    fn ask_again(cx: &mut VisualTestContext) -> bool {
        let button = cx.debug_bounds("transcribe-again").expect("drawn");
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    #[gpui_kit::test]
    fn a_transcript_can_be_replaced_after_asking(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 1);
        let engines = Arc::new(Engines::default());
        cx.update(|cx| cx.set_global(services(&engines)));
        let (view, cx) = page(cx, &lib, &id, &Arc::default());

        assert!(ask_again(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!((engines.files.load(Ordering::SeqCst), texts(&view, cx).len()), (0, 1), "cancelled");

        assert!(ask_again(cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(engines.files.load(Ordering::SeqCst), 1);
        assert_eq!(texts(&view, cx), [("one".to_owned(), Some("[zh] one".to_owned())), ("two".to_owned(), Some("[zh] two".to_owned()))]);
    }

    #[gpui_kit::test]
    fn transcribing_again_waits_for_running_work(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 1);
        cx.update(|cx| {
            cx.set_global(services(&Arc::default()));
            set_finishing(vec![id.clone()], cx);
        });
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        assert!(!ask_again(cx), "still being saved");
        cx.update(|_, cx| set_finishing(Vec::new(), cx));
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            assert!(v.can_transcribe(cx));
            v.transcribe(cx);
            assert!(!v.can_transcribe(cx), "a job runs");
        });
        cx.run_until_parked();
        assert!(ask_again(cx));
    }

    /// The old lines stay, and so does the reason, although nothing is left to translate.
    #[gpui_kit::test]
    fn a_failed_second_transcription_is_explained(cx: &mut TestAppContext) {
        for (engines, expected) in [
            (Engines { no_model: true, ..Default::default() }, "Couldn't transcribe this recording: no network"),
            (Engines { silent: true, ..Default::default() }, "No speech was found, so the current transcript was kept."),
        ] {
            let (_d, lib) = library();
            let id = meeting(&lib, MeetingStatus::Ready);
            add_lines(&lib, &id, 2);
            cx.update(|cx| cx.set_global(services(&Arc::new(engines))));
            let (view, cx) = page(cx, &lib, &id, &Arc::default());
            view.update(cx, |v, cx| v.transcribe(cx));
            cx.run_until_parked();
            reload(&view, cx);
            assert_eq!(texts(&view, cx).len(), 2);
            assert_eq!(cx.update(|_, cx| note(&id, cx)).map(|n| n.text), Some(expected.to_owned()));
        }
    }

    #[gpui_kit::test]
    fn playback_moves_the_highlight_and_keeps_it_visible(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 50);
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        let tick = |cx: &mut VisualTestContext, ms: u64| {
            cx.executor().advance_clock(Duration::from_millis(ms));
            cx.run_until_parked();
        };
        let top = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.list.list.logical_scroll_top().item_ix);
        cx.update(|window, cx| view.update(cx, |v, cx| v.play_from(1, window, cx)));
        assert_eq!((players.is_playing(), players.position(), top(cx)), (true, 2000, 0));

        players.position.store(60_500, Ordering::SeqCst);
        tick(cx, 100);
        view.read_with(cx, |v, _| assert_eq!((v.position_ms, v.current), (60_500, Some(30))));
        assert_eq!(top(cx), 30);

        // The user looks elsewhere: the list stays there for 3 s, then returns.
        view.update(cx, |v, cx| {
            v.scrolled_at.set(Some(cx.background_executor().now()));
            v.list.list.scroll_to(ListOffset { item_ix: 2, offset_in_item: px(0.0) });
            cx.notify();
        });
        tick(cx, 1000);
        assert_eq!(top(cx), 2);
        tick(cx, 2500);
        assert_eq!(top(cx), 30);

        // Paused: polling ends.
        cx.update(|window, cx| view.update(cx, |v, cx| v.toggle(window, cx)));
        players.position.store(90_000, Ordering::SeqCst);
        tick(cx, 1000);
        view.read_with(cx, |v, _| assert_eq!((v.position_ms, v.playing), (60_500, false)));
    }

    #[gpui_kit::test]
    fn clicking_a_line_or_the_slider_seeks(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 50);
        let players = Arc::<Players>::default();
        let (view, cx) = page(cx, &lib, &id, &players);
        let line = view.read_with(cx, |v, _| v.list.list.bounds_for_item(2)).expect("drawn");
        cx.simulate_click(line.center(), Default::default());
        assert_eq!((players.is_playing(), players.position()), (true, 4000));

        let slider = cx.debug_bounds("playback-slider").expect("drawn");
        cx.simulate_click(slider.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(players.position(), DURATION_MS / 2);
        view.read_with(cx, |v, _| {
            assert_eq!((v.position_ms, v.scrubbing, v.current), (DURATION_MS / 2, None, Some(25)));
            assert_eq!(v.list.list.logical_scroll_top().item_ix, 25);
        });
        assert!(players.is_playing());
    }

    /// A page whose meeting has two lines, and what reviews it.
    fn reviewed(cx: &mut TestAppContext, review: FakeReview) -> (tempfile::TempDir, Library, MeetingId, Arc<FakeReview>, Entity<MeetingView>, &mut VisualTestContext) {
        let (d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 2);
        let review = Arc::new(review);
        cx.update(|cx| {
            cx.set_global(services(&Arc::default()));
            set_reviewer(review.clone(), cx);
        });
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        (d, lib, id, review, view, cx)
    }

    /// What the page says its job is doing.
    fn working(view: &Entity<MeetingView>, cx: &mut VisualTestContext) -> Option<String> {
        view.read_with(cx, |v, cx| v.working(cx))
    }

    #[gpui_kit::test]
    fn a_review_says_how_far_its_download_is_and_then_what_it_does(cx: &mut TestAppContext) {
        let download = Progress { done: 120_400_000, total: 670_113_480 };
        let (_d, lib, id, review, view, cx) = reviewed(cx, FakeReview { reports: vec![download], ..Default::default() });
        assert_eq!(working(&view, cx), None);
        assert!(cx.debug_bounds("cancel-job").is_none(), "nothing runs");

        cx.update(|_, cx| start_review(&lib, &id, Work::Refining(Whisper::Small), cx));
        wait(cx, "the download says how far it is", |cx| working(&view, cx).as_deref() == Some("Downloading models… 120 of 670 MB"));
        assert!(cx.debug_bounds("cancel-job").is_some());

        review.allowed.store(1, Ordering::SeqCst);
        wait(cx, "the review itself starts", |cx| working(&view, cx).as_deref() == Some("Refining with Whisper Small…"));
        assert!(cx.debug_bounds("cancel-job").is_some(), "the review can be stopped as well");

        review.allowed.store(2, Ordering::SeqCst);
        wait(cx, "the review ends", |cx| working(&view, cx).is_none());
        assert_eq!((review.reviewed.load(Ordering::SeqCst), cx.update(|_, cx| note(&id, cx))), (1, None));
        assert!(cx.debug_bounds("cancel-job").is_none());
    }

    #[gpui_kit::test]
    fn a_review_says_how_much_of_it_is_done(cx: &mut TestAppContext) {
        let (_d, lib, id, review, view, cx) = reviewed(cx, FakeReview { allowed: 1.into(), percents: vec![0, 42], ..Default::default() });
        for (work, label) in [(Work::Refining(Whisper::Turbo), "Refining with Whisper Turbo… 42%"), (Work::Separating, "Identifying speakers… 42%")] {
            review.allowed.store(1, Ordering::SeqCst);
            cx.update(|_, cx| start_review(&lib, &id, work, cx));
            wait(cx, label, |cx| working(&view, cx).as_deref() == Some(label));
            review.allowed.store(2, Ordering::SeqCst);
            wait(cx, "the review ends", |cx| working(&view, cx).is_none());
            assert_eq!(cx.update(|_, cx| reached(&id, cx)), None);
        }
    }

    #[gpui_kit::test]
    fn a_review_uses_the_model_that_was_chosen(cx: &mut TestAppContext) {
        let (_d, lib, id, review, view, cx) = reviewed(cx, FakeReview { allowed: 1.into(), ..Default::default() });
        for (work, label, model) in [
            (Work::Refining(Whisper::Turbo), "Refining with Whisper Turbo…", Some(Whisper::Turbo)),
            (Work::Refining(Whisper::Small), "Refining with Whisper Small…", Some(Whisper::Small)),
            (Work::Separating, "Identifying speakers…", None),
        ] {
            review.allowed.store(1, Ordering::SeqCst);
            cx.update(|_, cx| start_review(&lib, &id, work, cx));
            wait(cx, label, |cx| working(&view, cx).as_deref() == Some(label));
            review.allowed.store(2, Ordering::SeqCst);
            wait(cx, "the review ends", |cx| working(&view, cx).is_none());
            // Downloaded for, then reviewed with.
            assert_eq!(std::mem::take(&mut *review.asked.lock().unwrap()), [model, model]);
        }
    }

    /// The menu promises what the downloads are.
    #[test]
    fn the_review_menu_offers_both_models_and_says_what_they_download() {
        let offered: Vec<_> = review_choices(|_| false).into_iter().map(|c| (c.work, c.title)).collect();
        assert_eq!(
            offered,
            [
                (Work::Separating, "Identify speakers"),
                (Work::Refining(Whisper::Turbo), "Refine with Whisper Turbo"),
                (Work::Refining(Whisper::Small), "Refine with Whisper Small"),
                (Work::Restoring, "Restore previous transcript"),
            ]
        );
        for (choice, download) in review_choices(|_| false).iter().zip(["up to 64 MB", "up to 595 MB", "up to 670 MB"]) {
            assert!(choice.description.contains(download), "{}: {}", choice.title, choice.description);
        }
        // Each for itself: Turbo is here, and what the others need is not.
        let says: Vec<_> = review_choices(|w| w == Some(Whisper::Turbo)).iter().map(|c| c.description.contains("download")).collect();
        assert_eq!(says, [true, false, true, false]);
        assert!(!review_choices(|_| true).iter().any(|c| c.description.contains("download")));
    }

    /// The meeting is not read again for it, so the page has to be told to draw.
    #[gpui_kit::test]
    fn the_page_is_drawn_again_when_a_download_moves_on(cx: &mut TestAppContext) {
        let download = Progress { done: 1_000_000, total: 63_570_941 };
        let (_d, lib, id, _review, view, cx) = reviewed(cx, FakeReview { reports: vec![download], ..Default::default() });
        let drawn = std::rc::Rc::new(std::cell::Cell::new(0));
        let _counting = cx.update(|_, cx| {
            let drawn = drawn.clone();
            cx.observe(&view, move |_, _| drawn.set(drawn.get() + 1))
        });
        cx.update(|_, cx| start_review(&lib, &id, Work::Separating, cx));
        cx.run_until_parked();
        let before = drawn.get();
        wait(cx, "the download says how far it is", |cx| working(&view, cx).as_deref() == Some("Downloading models… 1 of 64 MB"));
        assert!(drawn.get() > before, "nothing told the page that the download moved on");
        cx.update(|_, cx| stop_all(cx));
        wait(cx, "the job ends", |cx| working(&view, cx).is_none());
    }

    #[gpui_kit::test]
    fn a_review_is_cancelled_from_the_page_and_nobody_is_told(cx: &mut TestAppContext) {
        let download = Progress { done: 0, total: 63_570_941 };
        let (_d, lib, id, review, view, cx) = reviewed(cx, FakeReview { reports: vec![download], ..Default::default() });
        // While it downloads, and while it works.
        for let_through in [0, 1] {
            review.allowed.store(let_through, Ordering::SeqCst);
            cx.update(|_, cx| start_review(&lib, &id, Work::Separating, cx));
            let expected = if let_through == 0 { "Downloading models… 0 of 64 MB" } else { "Identifying speakers…" };
            wait(cx, expected, |cx| working(&view, cx).as_deref() == Some(expected));
            let cancel = cx.debug_bounds("cancel-job").expect("drawn");
            cx.simulate_click(cancel.center(), Default::default());
            wait(cx, "the job ends", |cx| working(&view, cx).is_none());
            assert_eq!(cx.update(|_, cx| note(&id, cx)), None, "they asked for it");
            assert_eq!(cx.update(|_, cx| reached(&id, cx)), None, "the next job does not start with this one's download");
        }
        assert_eq!(review.reviewed.load(Ordering::SeqCst), 0);
        assert_eq!(texts(&view, cx).len(), 2, "the transcript is as it was");
    }

    #[gpui_kit::test]
    fn a_review_that_cannot_get_its_models_says_why(cx: &mut TestAppContext) {
        let why = "Could not install silero_vad.onnx: curl: (6) Could not resolve host: github.com";
        let (_d, lib, id, review, view, cx) = reviewed(cx, FakeReview { broken: Some(why.into()), allowed: 2.into(), ..Default::default() });
        cx.update(|_, cx| start_review(&lib, &id, Work::Refining(Whisper::Small), cx));
        wait(cx, "the job ends", |cx| working(&view, cx).is_none());
        assert_eq!(cx.update(|_, cx| note(&id, cx)), Some(Note { text: why.into(), about: About::Transcription }));
        assert_eq!(review.reviewed.load(Ordering::SeqCst), 0);
    }

    #[gpui_kit::test]
    fn quitting_stops_a_review(cx: &mut TestAppContext) {
        let (_d, lib, id, review, view, cx) = reviewed(cx, FakeReview { allowed: 1.into(), ..Default::default() });
        cx.update(|_, cx| start_review(&lib, &id, Work::Refining(Whisper::Small), cx));
        wait(cx, "the review itself starts", |cx| working(&view, cx).as_deref() == Some("Refining with Whisper Small…"));
        cx.update(|_, cx| stop_all(cx));
        wait(cx, "the job ends", |cx| working(&view, cx).is_none());
        assert_eq!(review.reviewed.load(Ordering::SeqCst), 0);
    }

    #[gpui_kit::test]
    fn translations_do_not_move_the_line_on_top(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 50);
        let (view, cx) = page(cx, &lib, &id, &Arc::default());
        view.update(cx, |v, cx| {
            v.list.list.scroll_to(ListOffset { item_ix: 20, offset_in_item: px(5.0) });
            cx.notify();
        });
        cx.run_until_parked();
        let mut segs = lib.segments(&id).unwrap();
        segs[3].translation = Some("a\nmuch\nlonger\ntranslation".into());
        lib.replace_segments(&id, &segs).unwrap();
        reload(&view, cx);
        assert_eq!(texts(&view, cx)[3].1, segs[3].translation);
        let at = view.read_with(cx, |v, _| v.list.list.logical_scroll_top());
        assert_eq!((at.item_ix, at.offset_in_item), (20, px(5.0)));
    }
}
