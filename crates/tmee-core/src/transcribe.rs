//! Transcribes (and translates) a finished meeting from its track files.

use tmee_model::live::{Segment, SegmentId, SttEngine, Translator};
use tmee_model::{MeetingId, TrackKind};
use tmee_store::Library;

use crate::live::translate_missing;

/// Transcribes every existing audio track (system, mic), replaces the meeting's segments with
/// the result, records `locale`, translates when a translator is given and rewrites
/// `transcript.json`. Blocking. Returns the segment count.
///
/// A track that fails is skipped; the call fails (leaving the stored segments untouched) only
/// when no track could be transcribed. The meeting's `translate_to` is kept as it is.
pub fn transcribe_meeting(lib: &Library, id: &MeetingId, stt: &dyn SttEngine, locale: &str, translator: Option<&dyn Translator>) -> Result<usize, String> {
    let dir = lib.meeting_dir(id);
    let tracks = lib.tracks(id).map_err(|e| e.to_string())?;
    let mut segments = Vec::new();
    let mut transcribed = 0;
    let mut last_error = None;
    for kind in [TrackKind::System, TrackKind::Mic] {
        let Some(track) = tracks.iter().find(|t| t.kind == kind) else { continue };
        let path = dir.join(&track.file_name);
        if !path.exists() {
            continue;
        }
        match stt.transcribe_file(&path, locale) {
            Ok(updates) => {
                transcribed += 1;
                segments.extend(updates.into_iter().filter(|u| u.is_final).map(|u| Segment {
                    id: SegmentId::new(),
                    meeting: id.clone(),
                    track: kind,
                    start_ms: track.start_offset_ms + (u.start_s * 1000.0).round() as i64,
                    end_ms: track.start_offset_ms + (u.end_s * 1000.0).round() as i64,
                    text: u.text,
                    translation: None,
                }));
            }
            Err(e) => {
                eprintln!("tmee: meeting {id}: transcribing {} failed: {e}", track.file_name);
                last_error = Some(e);
            }
        }
    }
    if transcribed == 0 {
        return Err(last_error.unwrap_or_else(|| "no audio track to transcribe".into()));
    }
    segments.sort_by_key(|s| s.start_ms);
    let translate_to = lib.meeting(id).map_err(|e| e.to_string())?.translate_to;
    lib.replace_segments(id, &segments).map_err(|e| e.to_string())?;
    lib.set_meeting_languages(id, locale, translate_to.as_deref()).map_err(|e| e.to_string())?;
    if let Some(t) = translator {
        translate_missing(lib, id, t).map_err(|e| e.to_string())?;
    }
    lib.write_transcript_json(id).map_err(|e| e.to_string())?;
    Ok(segments.len())
}
