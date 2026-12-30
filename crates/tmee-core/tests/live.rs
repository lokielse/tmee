//! Live transcript pipeline with scripted fakes and frames published by hand.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use tmee_core::clock::MediaClock;
use tmee_core::live::{LiveConfig, LiveEvent, LiveTranscript, translate_missing};
use tmee_model::fake::{FakeStt, FakeTranslator};
use tmee_model::live::{Segment, SegmentId, SttEngine, SttUpdate, Translator};
use tmee_model::{AudioFrame, AudioPreset, FrameBus, MeetingId, TrackKind};
use tmee_store::{Library, NewMeeting};

const S: u64 = 1_000_000_000;
const RATE: u32 = 16_000;
/// 100 ms per frame: the fake emits one scripted update per frame.
const FRAME: usize = RATE as usize / 10;

fn setup() -> (tempfile::TempDir, Library, MeetingId) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    let id = l
        .create_meeting(NewMeeting { folder: l.inbox(), title: "t".into(), started_at: 1_000, audio_preset: AudioPreset::SystemAndMic, video: None })
        .unwrap()
        .id;
    (d, l, id)
}

fn cfg(meeting: &MeetingId) -> LiveConfig {
    LiveConfig { meeting: meeting.clone(), preset: AudioPreset::SystemAndMic, locale: "en-US".into(), tracks: vec![TrackKind::Mic] }
}

fn upd(is_final: bool, text: &str, start_s: f64, end_s: f64) -> SttUpdate {
    SttUpdate { is_final, text: text.into(), start_s, end_s }
}

/// Publishes 100 ms mic frames stamped from `from_s` (inclusive) to `to_s` (exclusive).
fn publish(bus: &FrameBus, from_s: f64, to_s: f64) {
    publish_track(bus, TrackKind::Mic, from_s, to_s);
}

/// The system track has two channels and the microphone one, as in a recording.
fn publish_track(bus: &FrameBus, track: TrackKind, from_s: f64, to_s: f64) {
    let channels = if track == TrackKind::System { 2 } else { 1 };
    let mut t = from_s;
    while t < to_s - 1e-9 {
        bus.publish(AudioFrame {
            track,
            host_time_ns: (t * S as f64).round() as u64,
            sample_rate: RATE,
            channels,
            samples: vec![0.0; FRAME * channels as usize].into(),
        });
        t += 0.1;
    }
}

/// Receives events into `log` until one matches `pred`; panics after 5 s.
fn wait_for(rx: &Receiver<LiveEvent>, log: &mut Vec<LiveEvent>, pred: impl Fn(&LiveEvent) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let e = rx.recv_timeout(left).unwrap_or_else(|_| panic!("timed out; events so far: {log:?}"));
        let hit = pred(&e);
        log.push(e);
        if hit {
            return;
        }
    }
}

fn start(l: &Library, bus: &FrameBus, clock: MediaClock, id: &MeetingId, stt: Arc<FakeStt>, tr: Result<Option<Arc<dyn Translator>>, String>) -> LiveTranscript {
    LiveTranscript::start(l.clone(), bus, clock, cfg(id), stt as Arc<dyn SttEngine>, tr)
}

fn zh() -> Result<Option<Arc<dyn Translator>>, String> {
    Ok(Some(Arc::new(FakeTranslator::new())))
}

/// Calls `finish` and returns every event, including those sent before.
fn finish(live: LiveTranscript, rx: &Receiver<LiveEvent>, mut log: Vec<LiveEvent>) -> Vec<LiveEvent> {
    live.finish();
    log.extend(rx.try_iter());
    log
}

fn pos(log: &[LiveEvent], pred: impl Fn(&LiveEvent) -> bool) -> usize {
    log.iter().position(pred).unwrap_or_else(|| panic!("missing event in {log:?}"))
}

#[test]
fn finals_are_stored_translated_and_timed() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().script(vec![upd(false, "hel", 1.0, 1.2), upd(true, "hello", 1.0, 1.8)]));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, zh());
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 2.0);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Translated { .. }));
    let log = finish(live, &rx, log);

    let listening = pos(&log, |e| matches!(e, LiveEvent::Listening));
    let partial = pos(&log, |e| matches!(e, LiveEvent::Partial { track: TrackKind::Mic, text, start_ms: 1000 } if text == "hel"));
    let fin = pos(&log, |e| matches!(e, LiveEvent::Final(s) if s.start_ms == 1000 && s.end_ms == 1800 && s.track == TrackKind::Mic && s.text == "hello"));
    let translated = pos(&log, |e| matches!(e, LiveEvent::Translated { text, .. } if text == "[zh] hello"));
    assert!(listening < partial && partial < fin && fin < translated, "{log:?}");
    assert!(matches!(log.last(), Some(LiveEvent::Saved)), "{log:?}");

    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].translation.as_deref(), Some("[zh] hello"));
    assert!(l.meeting_dir(&id).join("transcript.json").exists());
}

#[test]
fn a_line_after_a_silence_has_the_time_of_its_words_before_it_is_final() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    // What macOS says of words spoken 13 s into a silent track, then of the next line.
    let script = vec![
        upd(false, ".", 0.0, 6.0),
        upd(false, "We", 0.0, 14.0),
        upd(false, "We can start now and take our time", 0.0, 20.0),
        upd(true, "We can start now and take our time.", 13.1, 20.0),
        upd(false, "Good", 20.0, 21.0),
        upd(false, "Good, and a long line stays where it began", 20.0, 27.0),
        upd(true, "。", 20.0, 27.0),
    ];
    let live = start(&l, &bus, MediaClock::new(0), &id, Arc::new(FakeStt::new().script(script)), Ok(None));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 28.0);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Partial { text, start_ms: 20_000, .. } if text.is_empty()));
    let log = finish(live, &rx, log);

    let shown = log.iter().filter_map(|e| match e {
        LiveEvent::Partial { text, start_ms, .. } if !text.is_empty() => Some(*start_ms),
        _ => None,
    });
    assert_eq!(shown.collect::<Vec<_>>(), [13_000, 13_000, 20_000, 20_000], "{log:?}");
    assert!(log.iter().any(|e| matches!(e, LiveEvent::Final(s) if s.start_ms == 13_100)), "{log:?}");
    assert_eq!(l.segments(&id).unwrap().len(), 1, "a full stop alone is no sentence");
}

#[test]
fn paused_frames_are_not_transcribed() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let clock = MediaClock::new(0);
    clock.pause_at(S);
    clock.resume_at(3 * S);
    let stt = Arc::new(FakeStt::new().script(vec![upd(true, "after", 1.5, 1.9)]));
    let live = start(&l, &bus, clock, &id, stt.clone(), Ok(None));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 4.0);
    finish(live, &rx, log);

    assert_eq!(stt.pushed_frames(), 2 * RATE as u64);
    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].start_ms, 1500);
}

#[test]
fn stt_prepare_failure_never_touches_recording() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let recorder = bus.subscribe(100);
    let stt = Arc::new(FakeStt::new().slow_prepare(Duration::from_millis(500)).fail_prepare("no network"));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, zh());
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Preparing));
    // Published while prepare is still pending: the pipeline's queue buffers them.
    publish(&bus, 0.0, 5.0);
    assert!(rx.try_recv().is_err(), "prepare finished too early for this test");
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::SttFailed { track: None, reason } if reason.contains("no network")));
    publish(&bus, 5.0, 6.0);
    assert_eq!(recorder.try_iter().count(), 60);
    assert!(bus.dropped().iter().all(|&n| n == 0), "{:?}", bus.dropped());
    let log = finish(live, &rx, log);
    assert!(!log.iter().any(|e| matches!(e, LiveEvent::Listening)), "{log:?}");
    assert!(matches!(log.last(), Some(LiveEvent::Saved)), "{log:?}");
}

#[test]
fn preparing_is_reported_while_assets_install() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().slow_prepare(Duration::from_millis(50)));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, Ok(None));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    assert!(matches!(log[..], [LiveEvent::Preparing, LiveEvent::Listening]), "{log:?}");
    live.finish();
}

#[test]
fn nothing_follows_saved_when_prepare_ends_after_finish() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().slow_prepare(Duration::from_millis(200)).fail_prepare("late"));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, Ok(None));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Preparing));
    live.finish(); // does not wait for the pending prepare
    std::thread::sleep(Duration::from_millis(400));
    log.extend(rx.try_iter());
    assert!(matches!(log[..], [LiveEvent::Preparing, LiveEvent::Saved]), "{log:?}");
}

#[test]
fn translator_unavailable_reports_once_and_keeps_originals() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().script(vec![upd(true, "one", 0.0, 0.1), upd(true, "two", 0.1, 0.2)]));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, Err("download".into()));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 1.0);
    let log = finish(live, &rx, log);

    let unavailable: Vec<_> = log.iter().filter(|e| matches!(e, LiveEvent::TranslationUnavailable(_))).collect();
    assert_eq!(unavailable.len(), 1, "{log:?}");
    assert!(matches!(unavailable[0], LiveEvent::TranslationUnavailable(m) if m == "download"));
    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.len(), 2);
    assert!(segs.iter().all(|s| s.translation.is_none()));
}

#[test]
fn failed_translation_is_retried_at_finish() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().script(vec![upd(true, "hello", 0.0, 0.5)]));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, Ok(Some(Arc::new(FakeTranslator::failing_first(1)))));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 1.0);
    let log = finish(live, &rx, log);

    assert!(log.iter().any(|e| matches!(e, LiveEvent::Translated { text, .. } if text == "[zh] hello")), "{log:?}");
    assert_eq!(l.segments(&id).unwrap()[0].translation.as_deref(), Some("[zh] hello"));
}

#[test]
fn finish_flushes_volatile_tail() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().script(vec![upd(false, "bye", 0.5, 1.0)]));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, zh());
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 1.0);
    let log = finish(live, &rx, log);

    assert!(log.iter().any(|e| matches!(e, LiveEvent::Final(s) if s.text == "bye")), "{log:?}");
    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!((segs[0].text.as_str(), segs[0].start_ms, segs[0].end_ms), ("bye", 500, 1000));
    assert_eq!(segs[0].translation.as_deref(), Some("[zh] bye"));
}

#[test]
fn blank_finals_are_dropped() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().script(vec![upd(true, "  \n", 0.0, 0.1), upd(true, "", 0.1, 0.2), upd(true, "ok", 0.2, 0.3)]));
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, Ok(None));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 1.0);
    let log = finish(live, &rx, log);

    assert_eq!(log.iter().filter(|e| matches!(e, LiveEvent::Final(_))).count(), 1, "{log:?}");
    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), vec!["ok"]);
}

#[test]
fn translate_missing_fills_only_missing() {
    let (_d, l, id) = setup();
    let seg = |text: &str, start_ms: i64, translation: Option<&str>| Segment {
        speaker: None,
        id: SegmentId::new(),
        meeting: id.clone(),
        track: TrackKind::System,
        start_ms,
        end_ms: start_ms + 500,
        text: text.into(),
        translation: translation.map(Into::into),
    };
    l.add_segment(&seg("a", 0, Some("kept"))).unwrap();
    l.add_segment(&seg("b", 1000, None)).unwrap();
    l.add_segment(&seg("c", 2000, None)).unwrap();

    assert_eq!(translate_missing(&l, &id, &FakeTranslator::new()).unwrap(), 2);
    let got: Vec<_> = l.segments(&id).unwrap().into_iter().map(|s| s.translation.unwrap()).collect();
    assert_eq!(got, vec!["kept", "[zh] b", "[zh] c"]);
    assert_eq!(translate_missing(&l, &id, &FakeTranslator::failing()).unwrap(), 0);
}

#[test]
fn dead_analyzer_fails_only_its_track() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let recorder = bus.subscribe(100);
    let stt = Arc::new(FakeStt::new().script(vec![upd(true, "last words", 0.0, 0.1)]).die_after_script());
    let live = start(&l, &bus, MediaClock::new(0), &id, stt.clone(), Ok(None));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 0.1);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::SttFailed { track: Some(TrackKind::Mic), .. }));
    publish(&bus, 0.1, 3.0);
    let log = finish(live, &rx, log);

    assert_eq!(stt.pushed_frames(), FRAME as u64, "nothing is pushed after the analyzer died");
    assert_eq!(recorder.try_iter().count(), 30);
    assert!(bus.dropped().iter().all(|&n| n == 0), "{:?}", bus.dropped());
    assert_eq!(log.iter().filter(|e| matches!(e, LiveEvent::SttFailed { .. })).count(), 1, "{log:?}");
    assert!(matches!(log.last(), Some(LiveEvent::Saved)), "{log:?}");
    assert_eq!(l.segments(&id).unwrap()[0].text, "last words");
}

/// Translates `works` texts, then the service is gone: each call hangs for a while and fails.
struct DyingTranslator {
    works: usize,
    calls: AtomicUsize,
}

impl DyingTranslator {
    const HANG: Duration = Duration::from_millis(200);

    fn after(works: usize) -> Arc<Self> {
        Arc::new(DyingTranslator { works, calls: AtomicUsize::new(0) })
    }
}

impl Translator for DyingTranslator {
    fn translate(&self, text: &str) -> Result<String, String> {
        if self.calls.fetch_add(1, Ordering::SeqCst) < self.works {
            return Ok(format!("[zh] {text}"));
        }
        std::thread::sleep(Self::HANG);
        Err("translation stopped responding".into())
    }
    fn is_unavailable(&self) -> bool {
        self.calls.load(Ordering::SeqCst) > self.works
    }
}

/// `n` finals of 0.1 s each.
fn sentences(n: usize) -> Vec<SttUpdate> {
    (0..n).map(|i| upd(true, &format!("s{i}"), i as f64 * 0.1, (i + 1) as f64 * 0.1)).collect()
}

#[test]
fn an_unavailable_translator_is_called_once_and_does_not_hold_up_finish() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let stt = Arc::new(FakeStt::new().script(sentences(30)));
    let tr = DyingTranslator::after(1);
    let live = start(&l, &bus, MediaClock::new(0), &id, stt, Ok(Some(tr.clone())));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 3.0);
    let t = Instant::now();
    let log = finish(live, &rx, log);

    assert!(t.elapsed() < DyingTranslator::HANG * 5, "finish took {:?}", t.elapsed());
    assert_eq!(tr.calls.load(Ordering::SeqCst), 2, "one that worked, one that found out");
    assert_eq!(log.iter().filter(|e| matches!(e, LiveEvent::TranslationUnavailable(m) if m.contains("stopped responding"))).count(), 1, "{log:?}");
    assert!(matches!(log.last(), Some(LiveEvent::Saved)));
    // Left for the meeting page to fill in.
    let translated: Vec<_> = l.segments(&id).unwrap().iter().map(|s| s.translation.is_some()).collect();
    assert_eq!(translated.len(), 30);
    assert_eq!(translated.iter().filter(|t| **t).count(), 1);
}

/// Fails once in passing, translates one, then is gone for good.
struct FlakyThenDead(AtomicUsize);

impl Translator for FlakyThenDead {
    fn translate(&self, text: &str) -> Result<String, String> {
        match self.0.fetch_add(1, Ordering::SeqCst) {
            0 => Err("one bad sentence".into()),
            1 => Ok(format!("[zh] {text}")),
            _ => Err("gone".into()),
        }
    }
    fn is_unavailable(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 2
    }
}

/// The translation in between clears the first hint, so the end of translation is told again.
#[test]
fn losing_the_translator_is_reported_even_after_a_single_failure() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let tr = Arc::new(FlakyThenDead(AtomicUsize::new(0)));
    let live = start(&l, &bus, MediaClock::new(0), &id, Arc::new(FakeStt::new().script(sentences(5))), Ok(Some(tr.clone())));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 1.0);
    let log = finish(live, &rx, log);
    let told: Vec<_> = log.iter().filter_map(|e| if let LiveEvent::TranslationUnavailable(m) = e { Some(m.as_str()) } else { None }).collect();
    assert_eq!(told, ["one bad sentence", "gone"]);
    assert_eq!(tr.0.load(Ordering::SeqCst), 3, "no retry at finish either");
}

#[test]
fn translate_missing_stops_at_an_unavailable_translator() {
    let (_d, l, id) = setup();
    for i in 0..5 {
        let s = Segment {
            speaker: None,
            id: SegmentId::new(),
            meeting: id.clone(),
            track: TrackKind::Mic,
            start_ms: i * 1000,
            end_ms: i * 1000 + 500,
            text: format!("s{i}"),
            translation: None,
        };
        l.add_segment(&s).unwrap();
    }
    let tr = DyingTranslator::after(1);
    assert_eq!(translate_missing(&l, &id, &*tr).unwrap(), 1);
    assert_eq!(tr.calls.load(Ordering::SeqCst), 2);
}

const SENTENCE: &str = "So the plan is to ship on Friday.";

/// A recording of both tracks: the system track says `SENTENCE` from 1 s to 3 s and then
/// `system`, and the microphone what `mic` scripts.
fn both_tracks(l: &Library, bus: &FrameBus, id: &MeetingId, system: Vec<SttUpdate>, mic: Vec<SttUpdate>, translator: Arc<dyn Translator>) -> LiveTranscript {
    let system = std::iter::once(upd(true, SENTENCE, 1.0, 3.0)).chain(system).collect();
    let stt = Arc::new(FakeStt::new().script_for(2, system).script_for(1, mic));
    let cfg = LiveConfig { tracks: vec![TrackKind::System, TrackKind::Mic], ..cfg(id) };
    LiveTranscript::start(l.clone(), bus, MediaClock::new(0), cfg, stt as Arc<dyn SttEngine>, Ok(Some(translator)))
}

fn texts(l: &Library, id: &MeetingId) -> Vec<(TrackKind, String)> {
    l.segments(id).unwrap().into_iter().map(|s| (s.track, s.text)).collect()
}

#[test]
fn what_the_mic_repeats_of_the_system_track_is_no_line() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    // Heard by the microphone: fainter, a little later. Then the user answers.
    let mic = vec![upd(false, "the plan", 1.2, 1.6), upd(true, "the plan is to ship on Friday", 1.2, 2.9), upd(true, "Sounds good to me.", 3.5, 4.5)];
    let live = both_tracks(&l, &bus, &id, Vec::new(), mic, Arc::new(FakeTranslator::new()));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish_track(&bus, TrackKind::System, 0.0, 0.1);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Final(s) if s.track == TrackKind::System));
    publish(&bus, 0.0, 0.2);
    // The partial ends without a final: nothing is stored, translated or shown as a line.
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Echo { id: None }));
    publish(&bus, 0.2, 0.3);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Translated { text, .. } if text == "[zh] Sounds good to me."));
    let log = finish(live, &rx, log);

    let partial = pos(&log, |e| matches!(e, LiveEvent::Partial { track: TrackKind::Mic, .. }));
    let echo = pos(&log, |e| matches!(e, LiveEvent::Echo { .. }));
    assert!(partial < echo, "{log:?}");
    let finals: Vec<&str> = log.iter().filter_map(|e| if let LiveEvent::Final(s) = e { Some(s.text.as_str()) } else { None }).collect();
    assert_eq!(finals, [SENTENCE, "Sounds good to me."]);
    assert!(!log.iter().any(|e| matches!(e, LiveEvent::Translated { text, .. } if text == "[zh] the plan is to ship on Friday")), "{log:?}");
    assert_eq!(texts(&l, &id), [(TrackKind::System, SENTENCE.to_owned()), (TrackKind::Mic, "Sounds good to me.".to_owned())]);
}

#[test]
fn a_mic_line_is_taken_back_when_the_sentence_it_repeats_is_known() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    // The echo of a long sentence is recognized before the sentence has ended.
    let mic = vec![upd(true, "Wait a second.", 0.2, 0.9), upd(true, "the plan is to ship on Friday", 1.2, 2.9)];
    let live = both_tracks(&l, &bus, &id, vec![upd(true, "Any questions?", 3.2, 4.0)], mic, Arc::new(FakeTranslator::new()));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 0.2);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Translated { text, .. } if text == "[zh] the plan is to ship on Friday"));
    let echoed = l.segments(&id).unwrap().into_iter().find(|s| s.text == "the plan is to ship on Friday").expect("a line until the system track says it").id;
    assert!(!l.search("ship on Friday").unwrap().is_empty());

    publish_track(&bus, TrackKind::System, 0.0, 0.2);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Final(s) if s.text == "Any questions?"));
    let log = finish(live, &rx, log);

    let taken_back: Vec<&LiveEvent> = log.iter().filter(|e| matches!(e, LiveEvent::Echo { .. })).collect();
    assert_eq!(taken_back, [&LiveEvent::Echo { id: Some(echoed) }], "only the echo, and once: {log:?}");
    assert!(pos(&log, |e| matches!(e, LiveEvent::Echo { .. })) < pos(&log, |e| matches!(e, LiveEvent::Final(s) if s.track == TrackKind::System)));
    // What the user said before stays, and the sentence is found once.
    assert_eq!(
        texts(&l, &id),
        [(TrackKind::Mic, "Wait a second.".to_owned()), (TrackKind::System, SENTENCE.to_owned()), (TrackKind::System, "Any questions?".to_owned())]
    );
    assert_eq!(l.search("ship on Friday").unwrap().len(), 1);
    let saved = std::fs::read_to_string(l.meeting_dir(&id).join("transcript.json")).unwrap();
    assert!(!saved.contains("\"the plan is to ship on Friday\"") && saved.contains(SENTENCE), "{saved}");
}

/// Translates the echo only when it is told to go on.
struct Held(Receiver<()>);

impl Translator for Held {
    fn translate(&self, text: &str) -> Result<String, String> {
        if text == "the plan is to ship on Friday" {
            self.0.recv_timeout(Duration::from_secs(5)).map_err(|_| "nobody let the translation go on".to_owned())?;
        }
        Ok(format!("[zh] {text}"))
    }
}

#[test]
fn a_translation_that_comes_after_its_line_was_taken_back_is_dropped() {
    let (_d, l, id) = setup();
    let bus = FrameBus::new();
    let (go_on, held) = crossbeam_channel::bounded(1);
    let live = both_tracks(&l, &bus, &id, Vec::new(), vec![upd(true, "the plan is to ship on Friday", 1.2, 2.9)], Arc::new(Held(held)));
    let rx = live.events();
    let mut log = Vec::new();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Listening));
    publish(&bus, 0.0, 0.1);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Final(s) if s.track == TrackKind::Mic));
    // While it is being translated, the line turns out to be an echo.
    publish_track(&bus, TrackKind::System, 0.0, 0.1);
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Echo { id: Some(_) }));
    go_on.send(()).unwrap();
    wait_for(&rx, &mut log, |e| matches!(e, LiveEvent::Translated { text, .. } if text.contains(SENTENCE)));
    let log = finish(live, &rx, log);
    let translated: Vec<&str> = log.iter().filter_map(|e| if let LiveEvent::Translated { text, .. } = e { Some(text.as_str()) } else { None }).collect();
    assert_eq!(translated, [format!("[zh] {SENTENCE}")], "nothing is said about a line that is gone");
    assert_eq!(texts(&l, &id), [(TrackKind::System, SENTENCE.to_owned())]);
}
