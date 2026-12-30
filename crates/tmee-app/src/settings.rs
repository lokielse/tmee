//! User settings: the last recording choices, stored as JSON next to the library.
//!
//! Missing keys take their defaults and unknown keys are ignored, so older and newer versions of
//! the file both load. A file that is there and cannot be read is not taken for a missing one: the
//! launch asks the user (`settings_unreadable`) and keeps the file (`set_aside`).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tmee_ai::ProviderConfig;
use tmee_model::{AudioPreset, FolderId, VideoTargetKind};

pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+Cmd+R";
pub const DEFAULT_PAUSE_HOTKEY: &str = "Ctrl+Alt+Cmd+P";
pub const DEFAULT_MEETING_LANGUAGE: &str = "en-US";

/// A remembered video target. Display ids are stable while the display stays connected; window ids
/// are not stable across app launches, so `title` and `app` let the picker find the window again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureTargetRef {
    pub kind: VideoTargetKind,
    pub id: u32,
    pub title: String,
    pub app: String,
}

/// What opens when a recording starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartView {
    /// Only the status item.
    MenuBarOnly,
    /// The main window's live view (mode 2).
    MainWindow,
    /// The always-on-top captions panel (mode 3).
    #[default]
    Captions,
}

/// AI choices. API keys are not among them: they live in the Keychain (`keychain`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub providers: Vec<ProviderConfig>,
    /// The id of the provider that writes summaries.
    pub summary_provider: Option<String>,
    /// The id of the provider that answers questions. `None`: the one that writes summaries.
    pub ask_provider: Option<String>,
    /// The id of the provider that helps while a meeting is going on. `None`: the one that
    /// answers questions.
    pub assist_provider: Option<String>,
    /// The id of the provider that translates what is said. `None`: macOS does, on this Mac.
    pub translation_provider: Option<String>,
    /// How others call the user; used to find their tasks.
    pub user_name: Option<String>,
    /// Summarize each meeting once its transcript is there. Off until the user turns it on.
    pub auto_summarize: bool,
    /// Ids of the providers with a key in the Keychain. Looking there could ask the user for
    /// permission, only to draw a list.
    pub saved_keys: BTreeSet<String>,
}

impl AiSettings {
    pub fn summary_provider(&self) -> Option<&ProviderConfig> {
        let id = self.summary_provider.as_ref()?;
        self.providers.iter().find(|p| p.id == *id)
    }

    /// What answers questions about meetings: the provider chosen for that, else the one of
    /// summaries.
    pub fn ask_provider(&self) -> Option<&ProviderConfig> {
        let chosen = self.ask_provider.as_ref().and_then(|id| self.providers.iter().find(|p| p.id == *id));
        chosen.or_else(|| self.summary_provider())
    }

    /// What helps while a meeting is going on: the provider chosen for that, else the one of
    /// questions.
    pub fn assist_provider(&self) -> Option<&ProviderConfig> {
        let chosen = self.assist_provider.as_ref().and_then(|id| self.providers.iter().find(|p| p.id == *id));
        chosen.or_else(|| self.ask_provider())
    }

    /// The provider that translates instead of macOS. Never an agent: starting its program for
    /// every sentence is too slow for captions.
    pub fn translation_provider(&self) -> Option<&ProviderConfig> {
        let id = self.translation_provider.as_ref()?;
        self.providers.iter().find(|p| p.id == *id && p.cli.is_none())
    }
}

/// The Whisper that writes a transcript again from the saved audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whisper {
    /// Quick, and good with clear speech.
    Small,
    /// Large v3 turbo: gets more names, terms and quiet first words right, and takes longer.
    Turbo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub preset: AudioPreset,
    /// `None`: the system default input.
    pub mic_device_uid: Option<String>,
    /// `None`: no video.
    pub video: Option<CaptureTargetRef>,
    /// `None`: the Inbox.
    pub folder: Option<FolderId>,
    /// Global start/stop shortcut, e.g. `Ctrl+Alt+Cmd+R`.
    pub hotkey: String,
    /// Global shortcut that pauses a recording and goes on with it, e.g. `Ctrl+Alt+Cmd+P`.
    pub pause_hotkey: String,
    /// Meeting reminder notification (Task 11).
    pub reminder_enabled: bool,
    /// Write the transcript of each new recording again with this model, before its speakers are
    /// identified and it is summarized. Only a model that is installed does: none is downloaded
    /// for it.
    pub refine_after_recording: Option<Whisper>,
    /// Group voices locally before automatic summaries.
    pub identify_speakers: bool,
    /// The one-time permissions explanation was shown.
    pub permissions_explained: bool,
    /// Speech locale of meetings (BCP 47).
    pub meeting_language: String,
    /// Translation target. `None`: the OS's first preferred language.
    pub user_language: Option<String>,
    /// Translate when the meeting and user languages differ.
    pub translation_enabled: bool,
    /// Transcribe while recording.
    pub live_transcript: bool,
    pub start_view: StartView,
    /// Last captions panel frame: x, y, width, height in screen points.
    pub captions_bounds: Option<[f32; 4]>,
    /// The language of Tmee's own words (`Language::id`). `None`: the one for the user's macOS.
    pub app_language: Option<String>,
    /// Ask GitHub once a day whether there is a newer Tmee.
    pub check_for_updates: bool,
    /// The newest version a notification told about, so that each is told once.
    pub update_notified: Option<String>,
    /// The folder the recordings are in. `None`: the one a new user has, in Application Support.
    pub media_root: Option<PathBuf>,
    /// Where the recordings were before they were moved. They are still there, as a second copy
    /// that the user may remove.
    pub media_left_at: Option<PathBuf>,
    /// A folder for the recordings that could not be found at a launch, after which the user went
    /// on without it. The recordings made before are in it and nowhere else.
    pub media_away_at: Option<PathBuf>,
    /// The settings were lost, and with them the folder the recordings are in, if it was not the
    /// one a new user has. Until it is chosen again, a meeting without its files is one whose
    /// files are elsewhere.
    pub media_unknown: bool,
    pub ai: AiSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preset: AudioPreset::SystemAndMic,
            mic_device_uid: None,
            video: None,
            folder: None,
            hotkey: DEFAULT_HOTKEY.to_owned(),
            pause_hotkey: DEFAULT_PAUSE_HOTKEY.to_owned(),
            reminder_enabled: true,
            refine_after_recording: None,
            identify_speakers: false,
            permissions_explained: false,
            meeting_language: DEFAULT_MEETING_LANGUAGE.to_owned(),
            user_language: None,
            translation_enabled: true,
            live_transcript: true,
            start_view: StartView::Captions,
            captions_bounds: None,
            app_language: None,
            check_for_updates: true,
            update_notified: None,
            media_root: None,
            media_left_at: None,
            media_away_at: None,
            media_unknown: false,
            ai: AiSettings::default(),
        }
    }
}

/// A settings file that is there and cannot be read.
#[derive(Debug)]
pub struct Unreadable {
    /// What is wrong with it, for the user.
    pub reason: String,
    /// What could be read of it; the defaults for the rest.
    pub rest: Box<Settings>,
    /// Whether the file still says which folder the recordings are in.
    pub folder_known: bool,
}

/// The settings that can be read one by one, from a file that cannot be read as a whole.
fn salvage(bytes: &[u8]) -> (Settings, bool) {
    use serde_json::{Map, Value};
    let Ok(Value::Object(file)) = serde_json::from_slice(bytes) else { return (Settings::default(), false) };
    let mut good = Map::new();
    let mut folder_known = true;
    for (key, value) in file {
        let one = Map::from_iter([(key.clone(), value.clone())]);
        if serde_json::from_value::<Settings>(Value::Object(one)).is_ok() {
            good.insert(key, value);
        } else if key.starts_with("media_") {
            folder_known = false;
        }
    }
    (serde_json::from_value(Value::Object(good)).unwrap_or_default(), folder_known)
}

/// Keeps the unreadable file at `path` under another name beside it, where nothing is written
/// over, and writes what could be read of it as the new settings. Returns where the file is now.
/// When that fails, the file is where it was.
pub fn set_aside(path: &Path, why: &Unreadable) -> io::Result<PathBuf> {
    let name = |n: usize| if n == 1 { "settings-unreadable.json".to_owned() } else { format!("settings-unreadable-{n}.json") };
    let kept = (1..).map(|n| path.with_file_name(name(n))).find(|p| p.symlink_metadata().is_err()).expect("there is always another number");
    std::fs::rename(path, &kept)?;
    let settings = Settings { media_unknown: why.rest.media_unknown || !why.folder_known, ..(*why.rest).clone() };
    settings.save(path).inspect_err(|_| {
        if let Err(e) = std::fs::rename(&kept, path) {
            eprintln!("tmee: the unreadable settings stay in {}: {e}", kept.display());
        }
    })?;
    Ok(kept)
}

impl Settings {
    /// Reads `path`; the defaults when there is no file.
    pub fn read(path: &Path) -> Result<Settings, Unreadable> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(e) => return Err(Unreadable { reason: e.to_string(), rest: Box::default(), folder_known: false }),
        };
        // An object first: a list would pass for settings without any key.
        let object = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes);
        object.and_then(|_| serde_json::from_slice(&bytes)).map_err(|e| {
            let (rest, folder_known) = salvage(&bytes);
            Unreadable { reason: e.to_string(), rest: Box::new(rest), folder_known }
        })
    }

    /// Like `read`, with the defaults also for a file that cannot be read. What this returns must
    /// not be saved over such a file: whoever goes on to save uses `read`.
    pub fn load(path: &Path) -> Settings {
        Settings::read(path).unwrap_or_else(|e| {
            eprintln!("tmee: cannot read the settings {}: {}", path.display(), e.reason);
            Settings::default()
        })
    }

    /// Writes atomically (synced temporary file + rename), creating the directory if needed.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&json)?;
            // On disk before the rename, so a power loss never leaves an empty settings file.
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}

/// `~/Library/Application Support/Tmee/settings.json`
pub fn default_settings_path() -> Option<PathBuf> {
    tmee_store::default_db_path().ok()?.parent().map(|d| d.join("settings.json"))
}

#[cfg(test)]
mod tests {
    use tmee_ai::ProviderKind;
    use tmee_ai::cli::{AgentId, CliConfig};

    use super::*;

    #[test]
    fn the_settings_of_an_older_tmee_get_the_keys_that_pause() {
        let old: Settings = serde_json::from_str(r#"{ "hotkey": "Alt+F6", "reminder_enabled": false }"#).unwrap();
        assert_eq!(old, Settings { hotkey: "Alt+F6".into(), reminder_enabled: false, ..Default::default() });
        assert_eq!(old.pause_hotkey, DEFAULT_PAUSE_HOTKEY);
        // What was chosen is kept.
        let chosen: Settings = serde_json::from_str(&serde_json::to_string(&Settings { pause_hotkey: "Alt+F7".into(), ..Default::default() }).unwrap()).unwrap();
        assert_eq!(chosen.pause_hotkey, "Alt+F7");
    }

    #[test]
    fn questions_go_where_summaries_go_unless_another_provider_is_chosen() {
        let provider = |id: &str| ProviderConfig { id: id.into(), ..tmee_ai::presets().remove(0) };
        let mut ai = AiSettings { providers: vec![provider("a"), provider("b")], ..AiSettings::default() };
        assert_eq!(ai.ask_provider(), None, "nothing is chosen at all");
        ai.summary_provider = Some("a".into());
        assert_eq!(ai.ask_provider().map(|p| p.id.as_str()), Some("a"));
        ai.ask_provider = Some("b".into());
        assert_eq!(ai.ask_provider().map(|p| p.id.as_str()), Some("b"));
        assert_eq!(ai.summary_provider().map(|p| p.id.as_str()), Some("a"));
        // Settings written before questions existed.
        let old: AiSettings = serde_json::from_str(r#"{"summary_provider":"a"}"#).unwrap();
        assert_eq!(old.ask_provider, None);
    }

    #[test]
    fn help_during_a_meeting_goes_where_questions_go_unless_another_provider_is_chosen() {
        let provider = |id: &str| ProviderConfig { id: id.into(), ..tmee_ai::presets().remove(0) };
        let mut ai = AiSettings { providers: vec![provider("a"), provider("b"), provider("c")], ..AiSettings::default() };
        assert_eq!(ai.assist_provider(), None, "nothing is chosen at all");
        ai.summary_provider = Some("a".into());
        assert_eq!(ai.assist_provider().map(|p| p.id.as_str()), Some("a"));
        ai.ask_provider = Some("b".into());
        assert_eq!(ai.assist_provider().map(|p| p.id.as_str()), Some("b"));
        ai.assist_provider = Some("c".into());
        assert_eq!(ai.assist_provider().map(|p| p.id.as_str()), Some("c"));
        assert_eq!((ai.ask_provider().map(|p| p.id.as_str()), ai.summary_provider().map(|p| p.id.as_str())), (Some("b"), Some("a")));
        // One that is gone: as if none was chosen.
        ai.assist_provider = Some("gone".into());
        assert_eq!(ai.assist_provider().map(|p| p.id.as_str()), Some("b"));
        // Settings written before there was help during meetings.
        let old: AiSettings = serde_json::from_str(r#"{"summary_provider":"a","ask_provider":"b"}"#).unwrap();
        assert_eq!(old.assist_provider, None);
    }

    #[test]
    fn only_a_provider_with_an_api_translates() {
        let api = ProviderConfig { id: "api".into(), ..tmee_ai::presets().remove(0) };
        let agent = ProviderConfig { id: "agent".into(), kind: ProviderKind::Cli, cli: Some(CliConfig::new(AgentId::Claude)), ..api.clone() };
        let mut ai = AiSettings { providers: vec![api, agent], summary_provider: Some("api".into()), ..AiSettings::default() };
        assert_eq!(ai.translation_provider(), None, "macOS translates until a provider is chosen for it");
        ai.translation_provider = Some("api".into());
        assert_eq!(ai.translation_provider().map(|p| p.id.as_str()), Some("api"));
        // An agent starts a program for every answer: too slow for a sentence of a caption.
        ai.translation_provider = Some("agent".into());
        assert_eq!(ai.translation_provider(), None);
        ai.translation_provider = Some("gone".into());
        assert_eq!(ai.translation_provider(), None);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_taken_for_a_missing_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::read(&path).unwrap(), Settings::default());
        for broken in [&b""[..], b"{not json", b"[]", b"null", b"\xff\xfe"] {
            std::fs::write(&path, broken).unwrap();
            let why = Settings::read(&path).unwrap_err();
            assert!(!why.reason.is_empty() && !why.folder_known, "{why:?}");
            assert_eq!(*why.rest, Settings::default());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(!Settings::read(&path).unwrap_err().folder_known);
    }

    #[test]
    fn one_choice_that_cannot_be_read_does_not_take_the_others_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, br#"{"start_view":"hologram","media_root":"/Volumes/Disk/Tmee","hotkey":"Alt+F6","reminder_enabled":null}"#).unwrap();
        let why = Settings::read(&path).unwrap_err();
        assert_eq!(*why.rest, Settings { media_root: Some("/Volumes/Disk/Tmee".into()), hotkey: "Alt+F6".into(), ..Settings::default() });
        assert!(why.folder_known);
        // Nor is the folder known when it is what cannot be read.
        std::fs::write(&path, br#"{"media_root":7,"hotkey":"Alt+F6"}"#).unwrap();
        let why = Settings::read(&path).unwrap_err();
        assert_eq!((why.rest.hotkey.as_str(), why.folder_known), ("Alt+F6", false));
    }

    #[test]
    fn the_unreadable_file_is_kept_and_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for (n, name) in ["settings-unreadable.json", "settings-unreadable-2.json", "settings-unreadable-3.json"].into_iter().enumerate() {
            std::fs::write(&path, format!("broken {n}")).unwrap();
            let kept = set_aside(&path, &Settings::read(&path).unwrap_err()).unwrap();
            assert_eq!(kept, dir.path().join(name));
            assert_eq!(Settings::read(&path).unwrap(), Settings { media_unknown: true, ..Settings::default() });
        }
        for (n, name) in ["settings-unreadable.json", "settings-unreadable-2.json", "settings-unreadable-3.json"].into_iter().enumerate() {
            assert_eq!(std::fs::read_to_string(dir.path().join(name)).unwrap(), format!("broken {n}"));
        }
    }
}
