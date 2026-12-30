//! Live transcript pipeline: per-track bus subscribers feed speech streams, finals are timed on
//! the media timeline, stored and translated on a worker thread.
//!
//! Capture isolation: the pipeline only owns bounded bus queues (a full queue drops frames at the
//! bus, never blocking capture), and every engine or translator call runs on a pipeline thread,
//! never on the caller's. Failures and panics become events; nothing here can fail recording.

pub mod echo;
pub mod timeline;

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crossbeam_channel::{Receiver, Sender, never, select};
use tmee_model::live::{Segment, SegmentId, SttEngine, SttStream, SttUpdate, Translator};
use tmee_model::{AudioFrame, AudioPreset, FrameBus, MeetingId, TrackKind};
use tmee_store::Library;

use crate::clock::MediaClock;
use timeline::StreamTimeline;

/// Frames each track may queue on the bus before the bus drops them for this subscriber.
const QUEUE_FRAMES: usize = 500;
/// How long a final is remembered to tell echoes: a line and its echo end about together, but one
/// of them may be a long sentence that is only then known.
const ECHO_MEMORY_MS: i64 = 60_000;

/// Speech recognition shows the first words of a line about a second after they are said. When a
/// line's first words end later than this after its start, the start is that of a silence before.
const LONGEST_FIRST_WORDS_MS: i64 = 5_000;

/// How long before the end of its first words a line after a silence is taken to begin.
const FIRST_WORDS_MS: i64 = 1_000;

#[derive(Debug, Clone)]
pub struct LiveConfig {
    pub meeting: MeetingId,
    pub preset: AudioPreset,
    /// Speech locale of the meeting (BCP 47).
    pub locale: String,
    pub tracks: Vec<TrackKind>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// Speech assets are being installed (sent once, only when the engine reports progress below 1).
    Preparing,
    /// Assets are ready and the track streams are running.
    Listening,
    Partial { track: TrackKind, text: String, start_ms: i64 },
    Final(Segment),
    Translated { id: SegmentId, text: String },
    /// The microphone heard the speakers: what the mic track said only repeats the system track
    /// (`echo`). With an id, that final is no line of the transcript after all; without one, the
    /// mic track's partial ends without a final.
    Echo { id: Option<SegmentId> },
    /// `None`: preparing failed, so no track is transcribed.
    SttFailed { track: Option<TrackKind>, reason: String },
    /// Translation has a problem. Sent for the first text that failed, and once more when the
    /// translator is gone for good (nothing is translated after that).
    TranslationUnavailable(String),
    /// Sent by `finish`, always last.
    Saved,
}

/// State shared by every pipeline thread.
struct Shared {
    lib: Library,
    meeting: MeetingId,
    events: Sender<LiveEvent>,
    /// `true` once `Saved` was sent; later events are dropped. Every send holds this lock, so
    /// nothing can slip in after `Saved`.
    closed: Mutex<bool>,
    translation_reported: AtomicBool,
    /// The last finals of every track, to tell echoes. Held while a final is stored and sent, so
    /// the tracks' finals are judged one after the other.
    recent: Mutex<Vec<Segment>>,
}

impl Shared {
    fn emit(&self, e: LiveEvent) {
        let closed = self.closed.lock().unwrap_or_else(|p| p.into_inner());
        if !*closed {
            let _ = self.events.send(e);
        }
    }

    /// Sends `last` as the final event of the pipeline.
    fn close_with(&self, last: LiveEvent) {
        let mut closed = self.closed.lock().unwrap_or_else(|p| p.into_inner());
        if !*closed {
            let _ = self.events.send(last);
            *closed = true;
        }
    }

    fn translation_unavailable(&self, reason: String) {
        if !self.translation_reported.swap(true, Ordering::SeqCst) {
            self.emit(LiveEvent::TranslationUnavailable(reason));
        }
    }
}

/// Track threads, registered by the setup thread once preparing succeeded.
#[derive(Default)]
struct Tracks {
    stopped: bool,
    handles: Vec<JoinHandle<()>>,
}

enum Job {
    Translate(SegmentId, String),
    /// Retry the failed jobs once, then exit.
    Finish,
}

pub struct LiveTranscript {
    shared: Arc<Shared>,
    events: Receiver<LiveEvent>,
    tracks: Arc<Mutex<Tracks>>,
    /// Dropped by `finish`: track threads see the disconnect and stop.
    stop: Sender<()>,
    jobs: Option<Sender<Job>>,
    translator: Option<JoinHandle<()>>,
}

impl LiveTranscript {
    /// Subscribes to the bus and returns at once; preparing and starting the engine happen on
    /// pipeline threads. Never fails: problems are reported as events.
    ///
    /// `translator`: `Ok(None)` = translation off; `Err(msg)` = unavailable (reported once).
    pub fn start(
        lib: Library,
        bus: &FrameBus,
        clock: MediaClock,
        cfg: LiveConfig,
        stt: Arc<dyn SttEngine>,
        translator: Result<Option<Arc<dyn Translator>>, String>,
    ) -> LiveTranscript {
        let (events_tx, events) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared {
            lib,
            meeting: cfg.meeting.clone(),
            events: events_tx,
            closed: Mutex::new(false),
            translation_reported: AtomicBool::new(false),
            recent: Mutex::new(Vec::new()),
        });
        // Subscribe now so frames published while the engine prepares are queued, not lost.
        let receivers: Vec<_> = cfg.tracks.iter().map(|&t| (t, bus.subscribe_track(QUEUE_FRAMES, t))).collect();
        let (stop, stop_rx) = crossbeam_channel::bounded::<()>(0);
        let tracks = Arc::new(Mutex::new(Tracks::default()));

        let (mut jobs, mut worker) = (None, None);
        match translator {
            Ok(None) => {}
            Err(msg) => shared.translation_unavailable(msg),
            Ok(Some(t)) => {
                let (tx, rx) = crossbeam_channel::unbounded();
                let sh = shared.clone();
                match std::thread::Builder::new().name("tmee-live-translate".into()).spawn(move || run_translator(rx, &*t, &sh)) {
                    Ok(h) => (jobs, worker) = (Some(tx), Some(h)),
                    Err(e) => shared.translation_unavailable(format!("cannot start translation thread: {e}")),
                }
            }
        }

        let setup = Setup { shared: shared.clone(), clock, locale: cfg.locale, stt, receivers, stop: stop_rx, jobs: jobs.clone(), tracks: tracks.clone() };
        if let Err(e) = std::thread::Builder::new().name("tmee-live-setup".into()).spawn(move || setup.run()) {
            shared.emit(LiveEvent::SttFailed { track: None, reason: format!("cannot start speech thread: {e}") });
        }
        LiveTranscript { shared, events, tracks, stop, jobs, translator: worker }
    }

    pub fn events(&self) -> Receiver<LiveEvent> {
        self.events.clone()
    }

    /// Blocking; call off the main thread. Stops reading the bus (frames already queued are
    /// still transcribed), finishes every stream and stores its last finals, waits for the
    /// translation queue (retrying failed translations once), writes `transcript.json` and
    /// sends `Saved`. If the engine is still preparing, it is abandoned: nothing was heard yet.
    pub fn finish(self) {
        let handles = {
            let mut t = self.tracks.lock().unwrap_or_else(|p| p.into_inner());
            t.stopped = true;
            std::mem::take(&mut t.handles)
        };
        drop(self.stop);
        for h in handles {
            let _ = h.join(); // panics were already caught and reported inside
        }
        if let Some(jobs) = self.jobs {
            let _ = jobs.send(Job::Finish);
        }
        if let Some(h) = self.translator {
            let _ = h.join();
        }
        if let Err(e) = self.shared.lib.write_transcript_json(&self.shared.meeting) {
            eprintln!("tmee: live transcript {}: cannot write transcript.json: {e}", self.shared.meeting);
        }
        self.shared.close_with(LiveEvent::Saved);
    }
}

fn panic_message(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown panic".into())
}

/// Prepares the engine, then starts one thread per track.
struct Setup {
    shared: Arc<Shared>,
    clock: MediaClock,
    locale: String,
    stt: Arc<dyn SttEngine>,
    receivers: Vec<(TrackKind, Receiver<AudioFrame>)>,
    stop: Receiver<()>,
    jobs: Option<Sender<Job>>,
    tracks: Arc<Mutex<Tracks>>,
}

impl Setup {
    fn run(self) {
        let shared = &self.shared;
        let mut announced = false;
        let mut progress = |p: f64| {
            if p < 1.0 && !announced {
                announced = true;
                shared.emit(LiveEvent::Preparing);
            }
        };
        let prepared = catch_unwind(AssertUnwindSafe(|| self.stt.prepare(&self.locale, &mut progress)));
        let reason = match prepared {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(p) => Some(format!("speech engine crashed while preparing: {}", panic_message(&*p))),
        };
        if let Some(reason) = reason {
            // Dropping the receivers unsubscribes the pipeline from the bus.
            shared.emit(LiveEvent::SttFailed { track: None, reason });
            return;
        }

        let mut tracks = self.tracks.lock().unwrap_or_else(|p| p.into_inner());
        if tracks.stopped {
            return;
        }
        for (track, frames) in self.receivers {
            let worker = TrackWorker {
                track,
                shared: self.shared.clone(),
                clock: self.clock.clone(),
                locale: self.locale.clone(),
                stt: self.stt.clone(),
                jobs: self.jobs.clone(),
                stream: None,
                format_warned: false,
                line_start_ms: None,
            };
            let stop = self.stop.clone();
            let spawned = std::thread::Builder::new().name(format!("tmee-live-{}", track.as_str())).spawn(move || worker.run(frames, stop));
            match spawned {
                Ok(h) => tracks.handles.push(h),
                Err(e) => shared.emit(LiveEvent::SttFailed { track: Some(track), reason: format!("cannot start speech thread: {e}") }),
            }
        }
        if !tracks.handles.is_empty() {
            shared.emit(LiveEvent::Listening);
        }
    }
}

struct Stream {
    inner: Box<dyn SttStream>,
    updates: Receiver<SttUpdate>,
    sample_rate: u32,
    channels: u16,
    timeline: StreamTimeline,
}

struct TrackWorker {
    track: TrackKind,
    shared: Arc<Shared>,
    clock: MediaClock,
    locale: String,
    stt: Arc<dyn SttEngine>,
    jobs: Option<Sender<Job>>,
    stream: Option<Stream>,
    format_warned: bool,
    /// Where the line being spoken begins, from its first words on.
    line_start_ms: Option<i64>,
}

/// Why a track stopped transcribing early.
struct Failed(String);

impl TrackWorker {
    fn run(mut self, frames: Receiver<AudioFrame>, stop: Receiver<()>) {
        let (track, shared) = (self.track, self.shared.clone());
        let outcome = catch_unwind(AssertUnwindSafe(|| self.transcribe(&frames, &stop)));
        let reason = match outcome {
            Ok(Ok(())) => return,
            Ok(Err(Failed(reason))) => reason,
            Err(p) => format!("speech pipeline crashed: {}", panic_message(&*p)),
        };
        shared.emit(LiveEvent::SttFailed { track: Some(track), reason });
    }

    fn transcribe(&mut self, frames: &Receiver<AudioFrame>, stop: &Receiver<()>) -> Result<(), Failed> {
        loop {
            let updates = self.stream.as_ref().map_or_else(never, |s| s.updates.clone());
            select! {
                recv(frames) -> f => match f {
                    Ok(f) => self.on_frame(&f)?,
                    Err(_) => break, // bus gone
                },
                recv(updates) -> u => match u {
                    Ok(u) => self.on_update(u),
                    Err(_) => return Err(self.died()),
                },
                recv(stop) -> _ => break,
            }
        }
        // Transcribe what is already queued; the session has stopped publishing by now.
        for f in frames.try_iter().take(frames.len()) {
            self.on_frame(&f)?;
        }
        let Some(s) = self.stream.take() else { return Ok(()) };
        let finished = s.inner.finish();
        for u in s.updates.try_iter() {
            self.on_final_or_partial(u, &s.timeline);
        }
        finished.map_err(Failed)
    }

    /// The engine dropped its update channel: the analyzer died.
    fn died(&mut self) -> Failed {
        let s = self.stream.take().expect("updates come from a stream");
        let reason = s.inner.finish().err().unwrap_or_else(|| "speech analyzer stopped".into());
        Failed(reason)
    }

    fn on_frame(&mut self, f: &AudioFrame) -> Result<(), Failed> {
        let Some(media_ms) = self.clock.media_ms(f.host_time_ns) else { return Ok(()) }; // paused
        if self.stream.is_none() {
            let inner = self.stt.start(&self.locale, f.sample_rate, f.channels).map_err(Failed)?;
            let updates = inner.updates();
            self.stream = Some(Stream { inner, updates, sample_rate: f.sample_rate, channels: f.channels, timeline: StreamTimeline::new(f.sample_rate) });
        }
        let s = self.stream.as_mut().expect("started above");
        if (f.sample_rate, f.channels) != (s.sample_rate, s.channels) {
            if !std::mem::replace(&mut self.format_warned, true) {
                eprintln!(
                    "tmee: live transcript {}: {} format changed to {} Hz x{}; skipping those frames",
                    self.shared.meeting, self.track.as_str(), f.sample_rate, f.channels
                );
            }
            return Ok(());
        }
        let frame_count = f.samples.len() as u64 / f.channels.max(1) as u64;
        s.timeline.push(frame_count, media_ms);
        s.inner.push(&f.samples);
        Ok(())
    }

    fn on_update(&mut self, u: SttUpdate) {
        let s = self.stream.take().expect("updates come from a stream");
        self.on_final_or_partial(u, &s.timeline);
        self.stream = Some(s);
    }

    fn on_final_or_partial(&mut self, u: SttUpdate, timeline: &StreamTimeline) {
        let start_ms = timeline.media_ms(u.start_s);
        if !u.is_final {
            if !has_words(&u.text) {
                self.shared.emit(LiveEvent::Partial { track: self.track, text: String::new(), start_ms });
                return;
            }
            // Until a line is final, macOS counts the silence before it as part of it.
            let end_ms = timeline.media_ms(u.end_s);
            let first = if end_ms - start_ms > LONGEST_FIRST_WORDS_MS { end_ms - FIRST_WORDS_MS } else { start_ms };
            let start_ms = start_ms.max(*self.line_start_ms.get_or_insert(first));
            self.shared.emit(LiveEvent::Partial { track: self.track, text: u.text, start_ms });
            return;
        }
        self.line_start_ms = None;
        let end_ms = timeline.media_ms(u.end_s);
        let Some(seg) = final_segment(&self.shared.meeting, self.track, &u.text, start_ms, end_ms) else {
            // Whatever was shown of the line was nothing after all.
            self.shared.emit(LiveEvent::Partial { track: self.track, text: String::new(), start_ms });
            return;
        };
        let mut recent = self.shared.recent.lock().unwrap_or_else(|p| p.into_inner());
        recent.retain(|s| s.end_ms >= seg.start_ms - ECHO_MEMORY_MS);
        if echo::is_echo(&seg, &recent) {
            self.shared.emit(LiveEvent::Echo { id: None });
            return;
        }
        recent.push(seg.clone());
        if seg.track == TrackKind::System {
            // What the mic said before the sentence it repeats was known.
            let echoes: Vec<SegmentId> = recent.iter().filter(|s| echo::is_echo(s, &recent)).map(|s| s.id.clone()).collect();
            recent.retain(|s| !echoes.contains(&s.id));
            for id in echoes {
                if let Err(e) = self.shared.lib.remove_segment(&id) {
                    eprintln!("tmee: live transcript {}: cannot remove an echo: {e}", self.shared.meeting);
                }
                self.shared.emit(LiveEvent::Echo { id: Some(id) });
            }
        }
        if let Err(e) = self.shared.lib.add_segment(&seg) {
            eprintln!("tmee: live transcript {}: cannot store segment: {e}", self.shared.meeting);
        }
        // `Final` first: the worker may emit `Translated` for this id as soon as the job is queued.
        let job = Job::Translate(seg.id.clone(), seg.text.clone());
        self.shared.emit(LiveEvent::Final(seg));
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }
}

/// macOS hears a full stop in some silences, in which nothing is said.
fn has_words(text: &str) -> bool {
    text.contains(char::is_alphanumeric)
}

/// The stored form of a final result: its text trimmed; `None` when there are no words in it.
pub(crate) fn final_segment(meeting: &MeetingId, track: TrackKind, text: &str, start_ms: i64, end_ms: i64) -> Option<Segment> {
    let text = text.trim();
    has_words(text).then(|| Segment {
        speaker: None,
        id: SegmentId::new(),
        meeting: meeting.clone(),
        track,
        start_ms,
        end_ms: end_ms.max(start_ms),
        text: text.to_owned(),
        translation: None,
    })
}

/// FIFO translation worker. Runs until `Job::Finish` (or until every sender is gone), then retries
/// what failed once. Ends at once when the translator is unavailable for good: later jobs go
/// nowhere, and their segments stay untranslated in the store (the meeting page fills them in).
fn run_translator(jobs: Receiver<Job>, t: &dyn Translator, shared: &Shared) {
    let gone = |reason: String| {
        eprintln!("tmee: live transcript {}: translation is unavailable, the remaining sentences stay untranslated: {reason}", shared.meeting);
        shared.emit(LiveEvent::TranslationUnavailable(reason));
    };
    let mut failed = Vec::new();
    while let Ok(Job::Translate(id, text)) = jobs.recv() {
        if let Err(reason) = translate_one(t, shared, &id, &text) {
            if t.is_unavailable() {
                return gone(reason);
            }
            shared.translation_unavailable(reason);
            failed.push((id, text));
        }
    }
    for (id, text) in failed {
        if let Err(reason) = translate_one(t, shared, &id, &text) {
            if t.is_unavailable() {
                return gone(reason);
            }
            eprintln!("tmee: live transcript {}: translation failed again: {reason}", shared.meeting);
        }
    }
}

fn translate_one(t: &dyn Translator, shared: &Shared, id: &SegmentId, text: &str) -> Result<(), String> {
    let translated = catch_unwind(AssertUnwindSafe(|| t.translate(text)))
        .unwrap_or_else(|p| Err(format!("translator crashed: {}", panic_message(&*p))))?;
    match shared.lib.set_translation(id, &translated) {
        Ok(()) => {}
        // The line turned out to be an echo while it was translated.
        Err(tmee_store::Error::NotFound(_)) => return Ok(()),
        Err(e) => eprintln!("tmee: live transcript {}: cannot store translation: {e}", shared.meeting),
    }
    shared.emit(LiveEvent::Translated { id: id.clone(), text: translated });
    Ok(())
}

/// Translates the meeting's segments that have no translation yet; returns how many were filled.
/// Blocking. Segments whose translation fails stay untranslated; an unavailable translator ends it.
pub fn translate_missing(lib: &Library, id: &MeetingId, t: &dyn Translator) -> Result<usize, tmee_store::Error> {
    let mut filled = 0;
    let mut failures = 0;
    for s in lib.segments(id)?.into_iter().filter(|s| s.translation.is_none()) {
        match t.translate(&s.text) {
            Ok(tr) => {
                lib.set_translation(&s.id, &tr)?;
                filled += 1;
            }
            Err(e) => {
                if failures == 0 {
                    eprintln!("tmee: meeting {id}: translation failed: {e}");
                }
                failures += 1;
                if t.is_unavailable() {
                    break;
                }
            }
        }
    }
    if failures > 1 {
        eprintln!("tmee: meeting {id}: {failures} segments were not translated");
    }
    Ok(filled)
}
