//! Transcribes (and translates) a finished meeting from its track files.

use tmee_model::live::{SttEngine, Translator};
use tmee_model::{MeetingId, TrackKind};
use tmee_store::Library;

use crate::live::echo::without_echoes;
use crate::live::{final_segment, translate_missing};

/// Transcribes every existing audio track (system, mic), replaces those tracks' segments with the
/// result, records `locale`, translates when a translator is given and rewrites
/// `transcript.json`. Blocking. Returns how many segments were transcribed.
///
/// Only a track with new text has its segments replaced: one that fails, has no file or yields no
/// text keeps what it has. The call fails, leaving everything untouched, only when no track could be
/// transcribed. When no text at all was found, an existing transcript stays as it is (`Ok(0)`).
/// The meeting's `translate_to` is kept.
pub fn transcribe_meeting(lib: &Library, id: &MeetingId, stt: &dyn SttEngine, locale: &str, translator: Option<&dyn Translator>) -> Result<usize, String> {
    let dir = lib.meeting_dir(id);
    let tracks = lib.tracks(id).map_err(|e| e.to_string())?;
    let mut segments = Vec::new();
    let mut any_transcribed = false;
    let mut replaced = Vec::new();
    let mut last_error = None;
    for kind in [TrackKind::System, TrackKind::Mic] {
        let Some(track) = tracks.iter().find(|t| t.kind == kind) else { continue };
        let path = dir.join(&track.file_name);
        if !path.exists() {
            continue;
        }
        match stt.transcribe_file(&path, locale) {
            Ok(updates) => {
                any_transcribed = true;
                let before = segments.len();
                let at = |s: f64| track.start_offset_ms + (s * 1000.0).round() as i64;
                segments.extend(updates.iter().filter(|u| u.is_final).filter_map(|u| final_segment(id, kind, &u.text, at(u.start_s), at(u.end_s))));
                if segments.len() > before {
                    replaced.push(kind);
                }
            }
            Err(e) => {
                eprintln!("tmee: meeting {id}: transcribing {} failed: {e}", track.file_name);
                last_error = Some(e);
            }
        }
    }
    if !any_transcribed {
        return Err(last_error.unwrap_or_else(|| "no audio track to transcribe".into()));
    }
    let found = segments.len();
    let old = lib.segments(id).map_err(|e| e.to_string())?;
    if found == 0 && !old.is_empty() {
        return Ok(0);
    }
    segments.extend(old.into_iter().filter(|s| !replaced.contains(&s.track)));
    segments.sort_by_key(|s| s.start_ms);
    // The microphone's file has what it heard of the speakers.
    let segments = without_echoes(segments);
    let translate_to = lib.meeting(id).map_err(|e| e.to_string())?.translate_to;
    lib.replace_segments(id, &segments).map_err(|e| e.to_string())?;
    lib.set_meeting_languages(id, locale, translate_to.as_deref()).map_err(|e| e.to_string())?;
    if let Some(t) = translator {
        translate_missing(lib, id, t).map_err(|e| e.to_string())?;
    }
    lib.write_transcript_json(id).map_err(|e| e.to_string())?;
    Ok(found)
}
