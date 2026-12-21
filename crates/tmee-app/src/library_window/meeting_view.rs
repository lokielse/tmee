//! One meeting's page: header (back, title, meta line), the transcript and the player bar.
//!
//! Playback: the player opens in the background once the meeting is saved, and reopens when a
//! reload finds other track files (the .caf → .m4a swap). It belongs to the page: leaving the page
//! or closing the window drops it, and a player that opens too late is dropped with its task.
//!
//! Transcribing and translating (`Jobs`) belong to the app instead: they go on when the page is
//! left, at most one job runs per meeting, and every open page reloads when a job changes.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use objc2::AnyThread as _;
use objc2_foundation::{NSLocale, NSString};
use tmee_capture::macos::player::Player;
use tmee_core::live::translate_missing;
use tmee_core::transcribe::transcribe_meeting;
use tmee_model::{AudioPreset, MeetingId, MeetingStatus, TrackKind};
use tmee_store::{Library, Meeting};

use super::live_view::{LiveView, line_row};
use super::transcript_list::ListSync;
use super::{duration_label, started_at_label};
use crate::app_state::{LiveFactory, format_elapsed, translation_target};
use crate::settings::Settings;
use crate::transcript::TranscriptModel;

const POLL: Duration = Duration::from_millis(100);
/// After the user scrolled, playback leaves the list alone this long.
const SCROLL_REST: Duration = Duration::from_secs(3);
const SKIP_MS: i64 = 10_000;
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

/// English name of a BCP 47 language without its region: "English", "Chinese, Simplified". Only
/// Foundation, so quick and safe on the main thread.
fn language_name(id: &str) -> String {
    let mut parts = id.split(['-', '_']);
    let mut short = parts.next().unwrap_or_default().to_owned();
    if let Some(script) = parts.next().filter(|p| p.len() == 4) {
        short += &format!("-{script}");
    }
    let english = NSLocale::initWithLocaleIdentifier(NSLocale::alloc(), &NSString::from_str("en"));
    english.localizedStringForLocaleIdentifier(&NSString::from_str(&short)).to_string()
}

/// What transcribing and translating need. `library_window::set_services` replaces it; it is read
/// each time a job starts.
#[derive(Clone)]
pub struct Services {
    pub live: Arc<dyn LiveFactory>,
    /// The current settings: meeting language, user language, translation on or off.
    pub settings: Settings,
}

impl Global for Services {}

/// The language to transcribe the meeting in (its own, else the current setting) and the one to
/// translate it to: its own target, so one transcript never mixes two, else the current one.
/// `None`: translation is off or not needed.
fn languages(m: &Meeting, s: &Services) -> (String, Option<String>) {
    let from = m.language.clone().unwrap_or_else(|| s.settings.meeting_language.clone());
    let to = translation_target(&s.settings, m.translate_to.as_deref(), &*s.live, &from);
    (from, to)
}

// ---- background jobs ----

/// What a running job is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    /// Installing the speech model if it is missing.
    Preparing,
    Transcribing,
    Translating,
}

/// What the last job left to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Note {
    text: String,
    /// System Settings can fix it (a translation language to download).
    settings: bool,
}

impl Note {
    fn new(text: impl Into<String>) -> Note {
        Note { text: text.into(), settings: false }
    }
}

enum Job {
    Running(Work),
    Done(Note),
}

/// The jobs running for meetings, and the notes of finished ones.
#[derive(Default)]
struct Jobs(HashMap<MeetingId, Job>);

impl Global for Jobs {}

fn running(id: &MeetingId, cx: &App) -> Option<Work> {
    match cx.try_global::<Jobs>()?.0.get(id)? {
        Job::Running(w) => Some(*w),
        Job::Done(_) => None,
    }
}

fn note(id: &MeetingId, cx: &App) -> Option<Note> {
    match cx.try_global::<Jobs>()?.0.get(id)? {
        Job::Running(_) => None,
        Job::Done(n) => Some(n.clone()),
    }
}

fn set_working(id: &MeetingId, work: Work, cx: &mut App) {
    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(work));
}

fn finish_job(id: &MeetingId, note: Option<Note>, cx: &mut App) {
    let jobs = &mut cx.default_global::<Jobs>().0;
    match note {
        Some(n) => jobs.insert(id.clone(), Job::Done(n)),
        None => jobs.remove(id),
    };
}

/// Transcribes a saved meeting in the background, then translates it if wanted. Does nothing while
/// another job runs for this meeting.
fn start_transcription(lib: &Library, id: &MeetingId, cx: &mut App) {
    if running(id, cx).is_some() {
        return;
    }
    let Some(services) = cx.try_global::<Services>().cloned() else { return };
    let meeting = match lib.meeting(id) {
        Ok(m) => m,
        Err(e) => return finish_job(id, Some(Note::new(format!("Couldn't transcribe this recording: {e}"))), cx),
    };
    let (locale, to) = languages(&meeting, &services);
    let stt = services.live.stt();
    set_working(id, Work::Preparing, cx);
    let (lib, id) = (lib.clone(), id.clone());
    cx.spawn(async move |cx| {
        let prepare = cx.background_spawn({
            let (lib, id, stt, locale) = (lib.clone(), id.clone(), stt.clone(), locale.clone());
            async move {
                if meeting.language.is_none() {
                    // `transcribe_meeting` keeps the target language it finds.
                    lib.set_meeting_languages(&id, &locale, to.as_deref()).map_err(|e| e.to_string())?;
                }
                stt.prepare(&locale, &mut |_| {})
            }
        });
        let mut result = prepare.await.map(|()| 0);
        if result.is_ok() {
            cx.update(|cx| set_working(&id, Work::Transcribing, cx));
            // Translated by the next job, so the transcript shows as soon as it exists.
            let transcribe = cx.background_spawn({
                let (lib, id) = (lib.clone(), id.clone());
                async move { transcribe_meeting(&lib, &id, &*stt, &locale, None) }
            });
            result = transcribe.await;
        }
        cx.update(|cx| {
            let note = match result {
                Ok(0) => Some("No speech was found in this recording.".to_owned()),
                Ok(_) => None,
                Err(e) => Some(format!("Couldn't transcribe this recording: {e}")),
            };
            let transcribed = note.is_none();
            finish_job(&id, note.map(Note::new), cx);
            if transcribed {
                start_translation(&lib, &id, cx);
            }
        });
    })
    .detach();
}

/// Translates the meeting's untranslated lines in the background when translation is on and
/// needed. Does nothing while another job runs for this meeting.
fn start_translation(lib: &Library, id: &MeetingId, cx: &mut App) {
    if running(id, cx).is_some() {
        return;
    }
    let Some(services) = cx.try_global::<Services>().cloned() else { return };
    let Ok(meeting) = lib.meeting(id) else { return };
    let (from, Some(to)) = languages(&meeting, &services) else { return };
    set_working(id, Work::Translating, cx);
    let (lib, id) = (lib.clone(), id.clone());
    cx.spawn(async move |cx| {
        let translate = cx.background_spawn({
            let id = id.clone();
            async move { translate(&lib, &meeting, &id, &*services.live, &from, &to) }
        });
        let result = translate.await;
        cx.update(|cx| finish_job(&id, result.err(), cx));
    })
    .detach();
}

/// Blocking, and the Translation framework hangs on the main thread.
fn translate(lib: &Library, m: &Meeting, id: &MeetingId, live: &dyn LiveFactory, from: &str, to: &str) -> Result<(), Note> {
    let failed = |e: tmee_store::Error| Note::new(format!("Couldn't translate this transcript: {e}"));
    let translator = live.translator(from, to).map_err(|text| Note { text, settings: true })?;
    if m.translate_to.as_deref() != Some(to) {
        lib.set_meeting_languages(id, from, Some(to)).map_err(failed)?;
    }
    if translate_missing(lib, id, &*translator).map_err(failed)? == 0 {
        return Err(Note::new("Couldn't translate this transcript."));
    }
    lib.write_transcript_json(id).map_err(failed)
}

// ---- playback ----

/// The part of `Player` the page uses; tests fake it.
pub(super) trait Playback: Send {
    fn play(&self);
    fn pause(&self);
    fn seek(&self, ms: i64);
    fn position_ms(&self) -> i64;
    fn duration_ms(&self) -> i64;
    fn is_playing(&self) -> bool;
    fn set_rate(&self, rate: f32);
}

impl Playback for Player {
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

/// Opens a player over (file, offset in ms) tracks. Blocks: background threads only.
pub(super) type OpenPlayer = Arc<dyn Fn(&[(PathBuf, i64)]) -> Result<Box<dyn Playback>, String> + Send + Sync>;

pub(super) fn open_player() -> OpenPlayer {
    Arc::new(|tracks| Player::open(tracks).map(|p| Box::new(p) as Box<dyn Playback>))
}

enum PlayerState {
    /// Nothing to open yet: the meeting is still being saved, or the page was left.
    Waiting,
    Opening,
    Ready(Box<dyn Playback>),
    Failed(String),
}

/// The back button was clicked.
pub(super) struct Back;

pub(super) struct MeetingView {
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
    tracks: Vec<(PathBuf, i64)>,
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

    /// `stop` was called: nothing starts any more.
    left: bool,
    /// Missing translations were asked for since the page opened.
    translated: bool,
    _jobs: Subscription,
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
        let mut v = MeetingView {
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
            tracks: Vec::new(),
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
            left: false,
            translated: false,
            _jobs: cx.observe_global::<Jobs>(|v, cx| v.reload(v.folder.clone(), cx)),
        };
        v.reload(folder, cx);
        v
    }

    pub fn id(&self) -> &MeetingId {
        &self.id
    }

    /// Still recording or being encoded: its files are about to change.
    fn busy(&self) -> bool {
        self.meeting.as_ref().is_some_and(|m| matches!(m.status, MeetingStatus::Recording | MeetingStatus::Finalizing))
    }

    /// Reads the meeting again, keeping the scroll position and playback.
    pub fn reload(&mut self, folder: SharedString, cx: &mut Context<Self>) {
        if self.left {
            return;
        }
        self.folder = folder;
        self.error = self.load(cx).err().map(|e| format!("Couldn't read this meeting: {e}"));
        match running(&self.id, cx) {
            Some(Work::Translating) => self.translated = true,
            Some(_) => {}
            None => self.translate_once(cx),
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) -> tmee_store::Result<()> {
        let meeting = self.lib.meeting(&self.id)?;
        let model = TranscriptModel::from_segments(&self.lib.segments(&self.id)?, meeting.audio_preset);
        let tracks = self.lib.tracks(&self.id)?;
        self.meeting = Some(meeting);
        self.set_model(model);

        let dir = self.lib.meeting_dir(&self.id);
        let audio = tracks.iter().filter(|t| matches!(t.kind, TrackKind::System | TrackKind::Mic));
        let tracks: Vec<_> = audio.map(|t| (dir.join(&t.file_name), t.start_offset_ms)).collect();
        if self.busy() {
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

    /// Fills in missing translations, once per visit.
    fn translate_once(&mut self, cx: &mut Context<Self>) {
        if self.translated || self.busy() || self.meeting.is_none() || self.model.lines().iter().all(|l| l.translation.is_some()) {
            return;
        }
        start_translation(&self.lib, &self.id, cx);
        self.translated = running(&self.id, cx).is_some();
    }

    fn transcribe(&mut self, cx: &mut Context<Self>) {
        if !self.busy() {
            start_transcription(&self.lib, &self.id, cx);
        }
    }

    // ---- playback ----

    fn close_player(&mut self) {
        self.opening = None;
        self.poll = None;
        self.player = PlayerState::Waiting;
        self.scrubbing = None;
        self.playing = false;
    }

    /// The page is being left: playback stops now, not when the last frame showing it is gone.
    pub fn stop(&mut self) {
        self.left = true;
        self.close_player();
    }

    fn open_player(&mut self, tracks: Vec<(PathBuf, i64)>, cx: &mut Context<Self>) {
        if matches!(self.player, PlayerState::Ready(_)) {
            self.resume = Some((self.position_ms, self.playing));
        }
        self.close_player();
        self.player = PlayerState::Opening;
        self.tracks = tracks.clone();
        let open = self.open.clone();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let opened = cx.background_spawn(async move { open(&tracks) }).await;
            let _ = this.update(cx, |v, cx| v.opened(opened, cx));
        }));
    }

    fn opened(&mut self, opened: Result<Box<dyn Playback>, String>, cx: &mut Context<Self>) {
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
                if play {
                    self.play(cx);
                }
            }
            Err(e) => self.player = PlayerState::Failed(e),
        }
        cx.notify();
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

    /// Plays from the start of a line; one clicked while the player opens plays once it is open.
    fn play_from(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.model.lines().get(line).map(|l| l.start_ms) else { return };
        match self.player {
            PlayerState::Ready(_) => {
                self.seek(start, window, cx);
                self.play(cx);
            }
            PlayerState::Opening => self.resume = Some((start, true)),
            PlayerState::Waiting | PlayerState::Failed(_) => {}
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

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        let translating = running(&self.id, cx) == Some(Work::Translating);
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
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Back))),
            )
            .child(div().mt_1().w_full().truncate().text_size(px(17.0)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child(meta)
                    .when(translating, |d| d.child(Spinner::new().xsmall()).child("Translating…")),
            )
    }

    /// Instead of lines: why there are none, and "Transcribe" when that can help.
    fn render_empty(&self, note: Option<Note>, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let body = v_flex().flex_1().items_center().justify_center().gap_3().px_8().text_sm().text_color(t.muted_foreground);
        let working = |label: &'static str| h_flex().gap_2().child(Spinner::new().xsmall()).child(label);
        if self.meeting.is_none() {
            return body.children(self.error.clone());
        }
        let body = body.children(self.error.clone());
        if self.busy() {
            return body.child("Still being saved…");
        }
        match running(&self.id, cx) {
            Some(Work::Preparing) => body.child(working("Preparing the speech model…")),
            Some(_) => body.child(working("Transcribing…")),
            None => body
                .child("No transcript yet")
                .when_some(note, |d, n| d.child(div().max_w(px(360.0)).text_center().text_xs().child(n.text)))
                .child(
                    Button::new("transcribe")
                        .primary()
                        .small()
                        .label("Transcribe")
                        .disabled(!cx.has_global::<Services>())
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
                .child(line_row(line, t))
                .on_click(move |_, window, cx| {
                    let _ = this.update(cx, |v, cx| v.play_from(ix, window, cx));
                })
                .into_any_element()
        })
        .size_full()
        .py(px(6.0))
    }

    fn render_player(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        let bar = h_flex().flex_none().h(px(52.0)).w_full().gap(px(10.0)).px(px(16.0)).border_t_1().border_color(t.border).bg(t.sidebar);
        let ready = match &self.player {
            PlayerState::Failed(e) => {
                let text = format!("Can't play this recording: {e}");
                return bar.child(div().flex_1().min_w_0().truncate().text_xs().text_color(t.muted_foreground).child(text));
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
                .tooltip(if self.playing { "Pause (Space)" } else { "Play (Space)" })
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| {
                    v.toggle(window, cx);
                })),
        )
        .child(
            Button::new("back-10")
                .ghost()
                .xsmall()
                .icon(Icon::empty().path("icons/rotate-ccw.svg"))
                .label("10")
                .tooltip("Back 10 seconds")
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| v.skip_by(-SKIP_MS, window, cx))),
        )
        .child(
            Button::new("forward-10")
                .ghost()
                .xsmall()
                .icon(Icon::empty().path("icons/rotate-cw.svg"))
                .label("10")
                .tooltip("Forward 10 seconds")
                .disabled(!ready)
                .on_click(cx.listener(|v, _, window, cx| v.skip_by(SKIP_MS, window, cx))),
        )
        .child(time(self.scrubbing.unwrap_or(self.position_ms)))
        .child(
            div().flex_1().min_w_0().debug_selector(|| "playback-slider".into()).child(
                Slider::new(&self.slider).bg(t.primary).text_color(gpui_kit::white()).disabled(!ready).accessibility_label("Playback position"),
            ),
        )
        .child(time(self.duration_ms))
        .child(
            Button::new("rate").outline().xsmall().label(label).tooltip("Playback speed").disabled(!ready).dropdown_menu(move |mut menu, _, _| {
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

impl Render for MeetingView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = note(&self.id, cx);
        let page = v_flex().size_full().min_w_0().child(self.render_header(cx));
        let page = if self.model.lines().is_empty() {
            page.child(self.render_empty(note, cx))
        } else {
            let (hint, mut problem) = match note {
                Some(n) if n.settings => (Some(n.text), None),
                n => (None, n.map(|n| n.text)),
            };
            if self.error.is_some() {
                problem = self.error.clone();
            }
            page.children(LiveView::render_notes(problem, hint, cx.theme())).child(div().flex_1().min_h_0().child(self.render_list(cx)))
        };
        page.child(self.render_player(cx))
    }
}

/// Fakes shared with the main window's tests.
#[cfg(test)]
pub(super) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use tmee_model::fake::{FakeStt, FakeTranslator};
    use tmee_model::live::{Segment, SegmentId, SttEngine, SttStream, SttUpdate, Translator};
    use tmee_model::{AudioPreset, MeetingId, MeetingStatus, TrackKind};
    use tmee_store::{Library, NewMeeting, TrackRecord};

    use super::{OpenPlayer, Playback, Services};
    use crate::app_state::LiveFactory;
    use crate::settings::Settings;

    /// What every fake player opened through `Players::opener` did.
    #[derive(Default)]
    pub struct Players {
        pub opened: Mutex<Vec<Vec<(PathBuf, i64)>>>,
        pub alive: AtomicUsize,
        pub playing: AtomicUsize,
        pub position: AtomicI64,
        pub fail: Mutex<Option<String>>,
    }

    pub const DURATION_MS: i64 = 100_000;

    impl Players {
        pub fn opener(self: &Arc<Self>) -> OpenPlayer {
            let players = self.clone();
            Arc::new(move |tracks| {
                players.opened.lock().unwrap().push(tracks.to_vec());
                if let Some(e) = players.fail.lock().unwrap().clone() {
                    return Err(e);
                }
                players.alive.fetch_add(1, Ordering::SeqCst);
                players.position.store(0, Ordering::SeqCst);
                Ok(Box::new(FakePlayer(players.clone())) as Box<dyn Playback>)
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

    struct FakePlayer(Arc<Players>);

    impl Playback for FakePlayer {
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
        fn set_rate(&self, _: f32) {}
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
            if self.no_translation { Err("Download Chinese".into()) } else { Ok(Arc::new(FakeTranslator::new())) }
        }
        fn preferred_language(&self) -> String {
            "zh-Hans".into()
        }
    }

    pub fn services(engines: &Arc<Engines>) -> Services {
        Services { live: engines.clone(), settings: Settings::default() }
    }

    pub fn library() -> (tempfile::TempDir, Library) {
        let d = tempfile::tempdir().unwrap();
        let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
        (d, l)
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

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, ListOffset, TestAppContext, VisualTestContext, px};
    use tmee_model::{AudioPreset, FolderId, MeetingId, MeetingStatus, TrackKind};
    use tmee_store::{Library, Meeting};

    use super::test_support::*;
    use super::{MeetingView, Note, PlayerState, Services, Work, language_name, languages, meta_line, note, running, skip, started_at_label};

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

    fn page<'a>(cx: &'a mut TestAppContext, lib: &Library, id: &MeetingId, players: &Arc<Players>) -> (Entity<MeetingView>, &'a mut VisualTestContext) {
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
        assert_eq!(cx.update(|_, cx| note(&id, cx)), Some(Note { text: "Download Chinese".into(), settings: true }));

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
