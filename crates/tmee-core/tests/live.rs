//! Live transcript pipeline with scripted fakes and frames published by hand.

use std::sync::Arc;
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
    let mut t = from_s;
    while t < to_s - 1e-9 {
        bus.publish(AudioFrame {
            track: TrackKind::Mic,
            host_time_ns: (t * S as f64).round() as u64,
            sample_rate: RATE,
            channels: 1,
            samples: vec![0.0; FRAME].into(),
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
