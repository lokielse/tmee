//! Summarizing a meeting from a library, with a scripted model.

use tmee_ai::fake::FakeModel;
use tmee_ai::{AiError, BUILT_IN_TEMPLATE, Cancel, SummaryOptions, summarize};
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AudioPreset, MeetingId, TemplateId, TrackKind};
use tmee_store::{FolderContext, Library, NewMeeting, Summary, Template};

struct T {
    _dir: tempfile::TempDir,
    lib: Library,
    meeting: MeetingId,
}

fn library(lines: &[&str]) -> T {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("Library")).unwrap();
    let meeting = lib
        .create_meeting(NewMeeting { folder: lib.inbox(), title: "Release sync".into(), started_at: 1_797_000_000_000, audio_preset: AudioPreset::SystemAndMic, video: None })
        .unwrap()
        .id;
    for (i, text) in lines.iter().enumerate() {
        let start_ms = i as i64 * 61_000;
        lib.add_segment(&Segment { speaker: None, id: SegmentId::new(), meeting: meeting.clone(), track: TrackKind::System, start_ms, end_ms: start_ms + 1000, text: (*text).into(), translation: None }).unwrap();
    }
    T { _dir: dir, lib, meeting }
}

impl T {
    fn summarize(&self, model: &FakeModel, template: Option<TemplateId>) -> Result<Summary, AiError> {
        let o = SummaryOptions { language: "zh-Hans".into(), user_name: Some("Alex".into()), template };
        summarize(&self.lib, &self.meeting, model, &o, &Cancel::default(), &mut |_| {})
    }
}

#[test]
fn stores_a_summary_with_citations() {
    let t = library(&["Hello.", "We ship on Monday."]);
    let model = FakeModel::answering(&["## 决定\n- 周一发布", " [2][9]"]);
    let mut seen = String::new();
    let o = SummaryOptions { language: "zh-Hans".into(), user_name: Some("Alex".into()), template: None };
    let s = summarize(&t.lib, &t.meeting, &model, &o, &Cancel::default(), &mut |p| seen += p).unwrap();
    assert_eq!(s.body, "## 决定\n- 周一发布 [1:01](tmee://cite/2)");
    assert_eq!(s.citations.len(), 1);
    assert_eq!((s.citations[0].n, s.citations[0].text.as_str()), (2, "We ship on Monday."));
    assert_eq!((s.provider.as_str(), s.model.as_str(), s.language.as_str(), s.prompt_version), ("Fake", "fake-1", "zh-Hans", 1));
    assert_eq!((s.template_id.as_str(), s.template_name.as_str()), (BUILT_IN_TEMPLATE, "Default"));
    assert_eq!(t.lib.summaries(&t.meeting).unwrap(), [s]);
    assert!(seen.contains("[2][9]"), "the raw text is streamed");
    let request = &model.requests.lock().unwrap()[0];
    assert!(request.user.contains("Release sync") && request.user.contains("Started: 2026-12-1"), "{}", request.user);
    assert!(request.system.contains("Alex"));
}

#[test]
fn uses_the_folder_template_then_the_built_in() {
    let t = library(&["Hello."]);
    let template = |name: &str| {
        let t = Template { id: TemplateId::new(), name: name.into(), instructions: format!("Only {name}.") };
        (t.id.clone(), t)
    };
    let ((folders, a), (chosen, b)) = (template("Folder"), template("Chosen"));
    t.lib.save_template(&a).unwrap();
    t.lib.save_template(&b).unwrap();
    let context = FolderContext { brief: "About Atlas".into(), glossary: "".into(), template: Some(folders.clone()) };
    t.lib.set_folder_context(&t.lib.inbox(), &context).unwrap();

    let used = |template: Option<TemplateId>| {
        let model = FakeModel::answering(&["ok"]);
        let s = t.summarize(&model, template).unwrap();
        let r = model.requests.lock().unwrap()[0].clone();
        assert!(r.user.contains("About Atlas"));
        assert_eq!(r.system.contains(&format!("Only {}.", s.template_name)), s.template_id != BUILT_IN_TEMPLATE);
        s.template_name
    };
    assert_eq!(used(None), "Folder");
    assert_eq!(used(Some(chosen.clone())), "Chosen");
    assert_eq!(used(Some(TemplateId(BUILT_IN_TEMPLATE.into()))), "Default");
    // One summary per template.
    assert_eq!(t.lib.summaries(&t.meeting).unwrap().len(), 3);
    t.lib.delete_template(&chosen).unwrap();
    assert_eq!(used(Some(chosen)), "Default");
}

#[test]
fn an_error_or_cancel_stores_nothing_and_keeps_the_old_one() {
    let t = library(&["Hello."]);
    let old = t.summarize(&FakeModel::answering(&["old"]), None).unwrap();
    let failing = FakeModel::answering(&["half"]).failing(AiError::Quota("No credit.".into()));
    assert_eq!(t.summarize(&failing, None), Err(AiError::Quota("No credit.".into())));
    assert!(matches!(t.summarize(&FakeModel::answering(&[" \n"]), None), Err(AiError::Failed(m)) if m == "The model returned an empty answer."));
    let cancel = Cancel::default();
    cancel.cancel();
    let o = SummaryOptions { language: "en".into(), user_name: None, template: None };
    let r = summarize(&t.lib, &t.meeting, &FakeModel::answering(&["new"]).hanging(), &o, &cancel, &mut |_| {});
    assert_eq!(r, Err(AiError::Cancelled));
    assert_eq!(t.lib.summaries(&t.meeting).unwrap(), [old]);
}

#[test]
fn a_meeting_without_a_transcript_asks_no_model() {
    let t = library(&[]);
    let model = FakeModel::answering(&["x"]);
    assert!(matches!(t.summarize(&model, None), Err(AiError::Failed(m)) if m == "This meeting has no transcript yet."));
    assert!(model.requests.lock().unwrap().is_empty());
}

#[test]
fn a_meeting_deleted_meanwhile_is_an_error_not_a_panic() {
    let t = library(&["Hello."]);
    let o = SummaryOptions { language: "en".into(), user_name: None, template: None };
    let r = summarize(&t.lib, &t.meeting, &FakeModel::answering(&["x"]), &o, &Cancel::default(), &mut |_| t.lib.delete_meeting(&t.meeting).unwrap());
    assert!(matches!(r, Err(AiError::Failed(_))), "{r:?}");
    assert!(matches!(t.summarize(&FakeModel::answering(&["x"]), None), Err(AiError::Failed(_))));
}
