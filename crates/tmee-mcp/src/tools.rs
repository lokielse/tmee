//! The tools: definitions for `tools/list` and their read-only implementations.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use tmee_model::{FolderId, MeetingId};
use tmee_store::{Folder, Library, Meeting};

const NAMES: &[&str] = &["list_folders", "list_meetings", "get_transcript", "get_summary", "search"];

pub fn exists(name: &str) -> bool {
    NAMES.contains(&name)
}

pub fn definitions() -> Value {
    let read_only = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let tool = |name: &str, title: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "title": title,
            "description": description,
            "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
            "annotations": read_only,
        })
    };
    let meeting_id = json!({ "type": "string", "description": "Meeting id, from list_meetings or search." });
    json!([
        tool(
            "list_folders",
            "List folders",
            "Lists the library's folders (the Inbox first) with how many meetings each holds.",
            json!({}),
            &[],
        ),
        tool(
            "list_meetings",
            "List meetings",
            "Lists recorded meetings, newest first. Times are UTC (ISO 8601).",
            json!({
                "folder": { "type": "string", "description": "Only meetings in this folder: its id or its name (case-insensitive)." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "At most this many meetings (default 50)." },
            }),
            &[],
        ),
        tool(
            "get_transcript",
            "Get transcript",
            "Returns a meeting's transcript: one line per sentence with its speaker and its time from the start of the recording, in the original language and/or its translation.",
            json!({
                "meeting_id": meeting_id,
                "include": { "type": "string", "enum": ["both", "original", "translation"], "description": "Which text to return (default both)." },
            }),
            &["meeting_id"],
        ),
        tool(
            "get_summary",
            "Get summary",
            "Returns a meeting's AI summaries (Markdown, newest first) with the transcript sentences they cite. Citations are links to tmee://cite/<n>.",
            json!({ "meeting_id": meeting_id }),
            &["meeting_id"],
        ),
        tool(
            "search",
            "Search transcripts",
            "Full-text search of every transcript and translation, for a literal phrase (case-insensitive). Newest meetings first.",
            json!({
                "query": { "type": "string", "description": "The phrase to find." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "At most this many hits (default 20)." },
            }),
            &["query"],
        ),
    ])
}

pub fn call(lib: &Library, name: &str, args: &Value) -> Result<Value, String> {
    let args = args.as_object().ok_or("arguments must be an object")?;
    match name {
        "list_folders" => list_folders(lib),
        "list_meetings" => list_meetings(lib, args),
        "get_transcript" => get_transcript(lib, args),
        "get_summary" => get_summary(lib, args),
        "search" => search(lib, args),
        _ => Err(format!("unknown tool: {name}")),
    }
}

fn err(e: tmee_store::Error) -> String {
    e.to_string()
}

fn string_arg<'a>(args: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn required(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    match string_arg(args, key)?.map(str::trim) {
        Some(s) if !s.is_empty() => Ok(s.to_owned()),
        _ => Err(format!("`{key}` is required")),
    }
}

fn limit_arg(args: &Map<String, Value>, default: usize, max: usize) -> Result<usize, String> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_u64() {
            Some(n) if n >= 1 => Ok((n as usize).min(max)),
            _ => Err("`limit` must be a positive integer".into()),
        },
    }
}

fn list_folders(lib: &Library) -> Result<Value, String> {
    let mut counts: HashMap<FolderId, usize> = HashMap::new();
    for m in lib.list_meetings(None).map_err(err)? {
        *counts.entry(m.folder).or_default() += 1;
    }
    let inbox = lib.inbox();
    let folders: Vec<Value> = lib
        .list_folders()
        .map_err(err)?
        .into_iter()
        .map(|f| {
            json!({
                "id": f.id,
                "name": f.name,
                "is_inbox": f.id == inbox,
                "meetings": counts.get(&f.id).copied().unwrap_or(0),
                "created_at": iso_utc(f.created_at),
            })
        })
        .collect();
    Ok(json!({ "folders": folders }))
}

fn list_meetings(lib: &Library, args: &Map<String, Value>) -> Result<Value, String> {
    let folders = lib.list_folders().map_err(err)?;
    let filter = match string_arg(args, "folder")?.map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(wanted) => Some(
            folders
                .iter()
                .find(|f| f.id.0 == wanted)
                .or_else(|| folders.iter().find(|f| f.name.to_lowercase() == wanted.to_lowercase()))
                .ok_or_else(|| format!("no folder with the id or name `{wanted}`; see list_folders"))?
                .id
                .clone(),
        ),
    };
    let limit = limit_arg(args, 50, 500)?;
    let all = lib.list_meetings(filter.as_ref()).map_err(err)?;
    let total = all.len();
    let meetings: Vec<Value> = all.iter().take(limit).map(|m| meeting_json(m, &folders)).collect();
    Ok(json!({ "meetings": meetings, "total": total }))
}

fn meeting_json(m: &Meeting, folders: &[Folder]) -> Value {
    json!({
        "id": m.id,
        "title": m.title,
        "folder_id": m.folder,
        "folder": folders.iter().find(|f| f.id == m.folder).map(|f| f.name.as_str()),
        "started_at": iso_utc(m.started_at),
        "ended_at": m.ended_at.map(iso_utc),
        "duration": m.duration_ms.map(|d| clock(d as i64)),
        "status": m.status.as_str(),
        "audio": m.audio_preset.as_str(),
        "has_video": m.has_video,
        "language": m.language,
        "translated_to": m.translate_to,
    })
}

fn get_transcript(lib: &Library, args: &Map<String, Value>) -> Result<Value, String> {
    let id = MeetingId(required(args, "meeting_id")?);
    let (original, translation) = match string_arg(args, "include")?.unwrap_or("both") {
        "both" => (true, true),
        "original" => (true, false),
        "translation" => (false, true),
        other => return Err(format!("`include` must be both, original or translation, not `{other}`")),
    };
    let m = lib.meeting(&id).map_err(err)?;
    let lines: Vec<Value> = lib
        .segments(&id)
        .map_err(err)?
        .iter()
        .map(|s| {
            let mut line = json!({
                "time": clock(s.start_ms),
                "start_ms": s.start_ms,
                "end_ms": s.end_ms,
                "speaker": s.speaker_label(m.audio_preset),
            });
            if original {
                line["text"] = json!(s.text);
            }
            if translation {
                line["translation"] = json!(s.translation);
            }
            line
        })
        .collect();
    Ok(json!({
        "meeting_id": m.id,
        "title": m.title,
        "started_at": iso_utc(m.started_at),
        "language": m.language,
        "translated_to": m.translate_to,
        "segments": lines,
    }))
}

fn get_summary(lib: &Library, args: &Map<String, Value>) -> Result<Value, String> {
    let id = MeetingId(required(args, "meeting_id")?);
    let m = lib.meeting(&id).map_err(err)?;
    let summaries: Vec<Value> = lib
        .summaries(&id)
        .map_err(err)?
        .into_iter()
        .map(|s| {
            let citations: Vec<Value> = s
                .citations
                .iter()
                .map(|c| json!({ "n": c.n, "time": clock(c.start_ms), "start_ms": c.start_ms, "speaker": c.speaker, "text": c.text }))
                .collect();
            json!({
                "template": s.template_name,
                "created_at": iso_utc(s.created_at),
                "provider": s.provider,
                "model": s.model,
                "language": s.language,
                "body": s.body,
                "citations": citations,
            })
        })
        .collect();
    Ok(json!({ "meeting_id": m.id, "title": m.title, "summaries": summaries }))
}

fn search(lib: &Library, args: &Map<String, Value>) -> Result<Value, String> {
    let query = required(args, "query")?;
    let limit = limit_arg(args, 20, 100)?;
    let hits: Vec<Value> = lib
        .search(&query)
        .map_err(err)?
        .into_iter()
        .take(limit)
        .map(|h| json!({ "meeting_id": h.meeting, "title": h.title, "time": clock(h.start_ms), "start_ms": h.start_ms, "excerpt": h.excerpt }))
        .collect();
    Ok(json!({ "query": query, "hits": hits }))
}

/// `H:MM:SS` from milliseconds.
fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Unix milliseconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(1_766_138_400_000), "2025-12-19T10:00:00Z");
        assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(clock(3_723_999), "1:02:03");
        assert_eq!(clock(-5), "0:00:00");
    }
}
