# Tmee — Design

Date: 2026-12-19
Status: Draft for approval

## 1. Intent

Tmee is an open-source desktop meeting companion for people who join meetings held in a language
that is not their first language. It works without the meeting app's own recording, so forgetting
to press "Record" in Microsoft Teams (or Zoom, a browser call, a phone call on speaker) no longer
means losing the meeting.

It records audio (and optionally the screen), shows a live transcript with a translation into the
user's language, and after the meeting lets the user review the transcript with synced playback,
get an AI summary, ask questions, and organize meetings into project folders.

It is built for everyone in this situation, not for one person or one company. Compliance with a
given employer's recording policy is the user's responsibility and out of scope for the product.

## 2. Goals, non-goals, anti-goals

### Goals

- Record independently of any meeting app: system audio + microphone as two separate tracks,
  optional screen or window video.
- Three presentation modes while recording, switchable at any time:
  1. **Menu bar only** — no window at all; status icon with elapsed time and a small menu.
  2. **Main window** — a normal window the user can drag to an external display.
  3. **Floating captions** — an always-on-top, resizable, translucent panel with live transcript and
     translation. Being visible to others during screen sharing is acceptable.
- Live speech-to-text on the device, live translation into the user's language.
- After the meeting: full transcript with speakers, synced audio/video playback, AI summary,
  folder-based organization, rename speakers.
- Multi-provider AI for all text work (translation, summary, Q&A, explanations): API providers and
  local models, plus CLI agents (Claude Code, Codex, Antigravity, Cursor) for non-realtime tasks.
- Agent-friendly: an MCP server exposing meetings, transcripts and summaries.
- Configurable meeting language and user language; works when they are the same (no translation,
  still transcribe/summarize).
- macOS first; the architecture keeps a Windows port feasible without rewriting the core.

### Non-goals (v1)

- Windows and Linux builds (designed for, not shipped).
- Cloud speech-to-text. Audio never leaves the machine. (The STT layer is pluggable, but no cloud
  engine ships in v1.)
- Meeting bots that join calls; calendar integration and auto-start recording.
- Sync/collaboration servers and syncing the library through iCloud/Dropbox. Data is local.
- Editing or exporting video.

### Anti-goals (failure even if it "works")

- Losing a recording because translation, AI, or transcription failed. Capture must be isolated
  from everything downstream.
- Mode 1 showing any window or Dock icon during recording.
- A generic, templated-looking UI. The UI must feel native and carefully crafted.
- Silently attributing tasks to the user in summaries when the transcript does not support it.

## 3. Constraints and decisions made

| Area | Decision |
| --- | --- |
| Platform | macOS first, Apple Silicon. Windows later, sharing the Rust core. |
| UI framework | **gpui-kit** (longbridge/gpui-kit, v1.0, Rust, Apache-2.0). Rune was rejected: no tagged release yet. |
| Architecture | Rust core shared across platforms + thin per-platform layer for capture, OS speech/translation APIs, menu bar and window behaviors. |
| Audio | Local STT only. Text AI may be local or cloud, user's choice per task. |
| AI providers | Multi-provider, in two equal modes: an API key (mainstream APIs + OpenAI-compatible, incl. Ollama/LM Studio) or a subscription (the vendor's own CLI agent). Every provider's base URL can be changed. No assumption about which accounts a user has. |
| Speakers | Automatic diarization after the meeting, user renames speakers; names reused later. |
| Teams speaker names | Teams' own transcript the user turns on is personal and disappears after the meeting, so importing it afterwards is not possible. Read it live via macOS Accessibility instead (see §6.6), validated early by a spike. |
| Organization | One-level folders ("projects"), each meeting in exactly one folder; an Inbox for unfiled meetings. |
| Repo language | All repository content in English. |

## 4. Approaches considered

### Platform and architecture

- **A. macOS only, fully native (SwiftUI/AppKit).** Best native feel and fastest to build, but a
  Windows version means a full rewrite.
- **B. macOS first, Rust core shared, thin platform layer (chosen).** Slightly more upfront work;
  Windows later means a new platform layer and UI adjustments, not a rewrite.
- **C. macOS and Windows both in v1.** Largest audience, but a much later first release and hard to
  test for a maintainer who uses macOS.

### UI framework within B

- **gpui-kit (chosen).** Stable 1.0 API, production use (Longbridge Pro), virtual lists, markdown,
  tables, dock layouts. Gaps: tray/status item and always-on-top panels are not documented, so the
  platform layer may need to provide them.
- **Rune.** Has tray, non-activating overlays and multi-window built in, but is pre-release with no
  tags and does not accept outside contributions.
- **Tauri (webview).** Mature and cross-platform, but harder to reach the refined native feel wanted.
- **Native UI per platform over a Rust core.** Best macOS feel, but the UI is written twice.

## 5. User experience

### 5.1 Starting and stopping

- Start from the menu bar icon or a global hotkey. Before starting, the user can choose:
  audio source preset (system + mic, or mic only for speakerphone calls), whether to record video
  (whole display or a chosen window), target folder (default Inbox), and initial mode.
  The last choices are remembered so starting is one click.
- **Meeting reminder (added):** when the microphone becomes active in a known meeting app (Teams,
  Zoom, Webex, Meet in a browser) and Tmee is not recording, show a notification "Start recording?"
  with one-click start. Can be turned off.
- Pause, resume, stop from the menu bar menu, the main window, or the hotkey.
- **Health warnings (added):** notify if a track has been silent for a configurable time while the
  other is active, if system audio is blocked (only digital silence while the mic is active, see
  §6.2), if a capture device disappears or fails to start (recording continues with the other
  track), if a track can no longer be saved, or if disk space is low.

### 5.2 Modes during recording

```
Mode 1  menu bar:  ● 23:41      click → Pause / Stop / Show main window / Show captions
Mode 2  main window: live bilingual transcript (left), AI side panel (right, phase 2)
Mode 3  floating panel:
        ┌──────────────────────────────────┐
        │ Alice  We moved the release to … │   always on top, translucent,
        │        我们把发布改到了周一。      │   resizable, does not steal focus
        └──────────────────────────────────┘
```

- Mode 1 shows no window and no Dock icon (app runs as an accessory app).
- Modes can be combined (main window on the external display plus captions panel) and switched any
  time without affecting the recording.
- Live speaker labels are "Me" (mic track) and "Others" (system track). Real names appear live only
  if the Teams Accessibility reader (§6.6) is enabled and working; otherwise names come after the
  meeting from diarization and renaming.
- Captions show the original text streaming as it is recognized; the translation appears once the
  segment is final. The panel can show the last N lines and scrolls back on hover.

### 5.3 Library and review window

```
┌ Folders / meetings ┐┌ Transcript ─────────────────────────┐┌ Summary | Ask ─────┐
│ ▾ Atlas            ││ 10:02 Alice                         ││ Decisions           │
│   · Dec 18 Sync    ││ We moved the release to Monday.     ││ · Release → Monday  │
│   · Dec 16 Review  ││ 我们把发布改到了周一。               ││   [10:02] ▶         │
│ ▸ Nova             ││ 10:03 Me                            ││ My tasks …          │
│ ▸ Inbox            ││ …                                   ││                     │
└────────────────────┘└─ ▶ ━━━━━●━━━━━━ audio/video player ──┘└─────────────────────┘
```

- Click any line or any timestamp in the summary to seek the player; the playing line is
  highlighted. Video, when present, shows above or beside the transcript.
- Speakers can be renamed (applies to all their segments); known names are offered for reuse.
- Drag meetings between folders. Rename meetings (default title: date + detected app + time).
- Full-text search across all meetings, original and translated text.
- Folder settings: optional **project brief** (a few sentences) and **glossary** (names, products,
  acronyms). Both are injected into live translation, summaries, and Q&A for meetings in that folder.
- Export a meeting as Markdown (summary + transcript) and SRT.
- Delete a meeting removes all its files and rows.

### 5.4 Summary

- Default template, in the user's language: decisions, my tasks, others' tasks, open questions.
  Each item cites the original sentence and its timestamp. Owner or due date without support in the
  transcript is marked "unconfirmed". Negations, reschedules and corrections must be respected.
- Users can define their own templates; a folder can set a default template.
- The user's own name (configured once) is used to identify "my tasks"; the mic track is "Me".

### 5.5 Languages

- Settings: user language (default from the OS) and default meeting language (default English),
  overridable per recording and per folder.
- When the meeting language equals the user language, translation is off; everything else works.
- UI localization: English and Simplified Chinese at launch; strings externalized for more.

### 5.6 Visual direction

Native and quiet as the base (system font, translucent floating panel, restrained single accent,
follows the system light/dark appearance and accent color), plus two borrowed details:

- **Bilingual hierarchy:** original and translation are clearly distinguished by weight and color;
  in the floating panel the translation is the larger line, since that is what the user reads.
- **Speaker colors:** each speaker gets a stable color used in captions, transcript and the playback
  timeline.

Fonts: SF Pro / PingFang via the system. UI design work should use design-review tooling
(frontend-design skill; impeccable if installed) on HTML mockups before implementation.

## 6. Architecture

### 6.1 Process and module layout

One app process plus an optional MCP process, all from one Cargo workspace:

```
crates/
  tmee-app        gpui-kit UI: menu bar, windows, floating panel, settings (macOS first)
  tmee-core       session orchestration, pipelines, domain model (platform-agnostic)
  tmee-capture    capture traits + macOS implementation (Core Audio taps, mic, ScreenCaptureKit)
  tmee-stt        STT engine trait + engines
  tmee-diarize    speaker diarization
  tmee-ai         provider abstraction: API providers + CLI agents, prompt templates
  tmee-store      library on disk + SQLite (with FTS5)
  tmee-mcp        MCP server (stdio), read-only over the store
  tmee-platform   per-OS glue (status item, panel window level, notifications, hotkeys, AX reader)
macos/TmeeKit     small Swift package for Swift-only Apple APIs, exposed to Rust via a C ABI
```

The builder chooses the exact Rust↔Swift bridging approach (e.g. swift-bridge or a hand-written
C ABI) and whether objc2 bindings cover the rest.

### 6.2 Capture (isolated from everything else)

- **System audio:** Core Audio process tap (macOS 14.2+) on the default output, excluding Tmee's
  own audio. Requires the system-audio recording permission. Without it the tap does not fail and
  still delivers frames, but only digital silence (exact zeros); Tmee detects zeros on the system
  track while the mic picks up speech and points the user to the setting (the private TCC API is
  not used).
- **Microphone:** separate track from the selected input device. When the system track is also
  recorded, the mic is captured with macOS voice processing (acoustic echo cancellation) so remote
  voices played on speakers do not leak into the "Me" track; as a safety net, near-duplicate
  segments appearing on both tracks at the same time are dropped from the mic side.
- **Mic-only preset** (e.g. phone call on speaker): there is no "Me" track; the mic track is
  diarized like the system track and the user renames speakers, including themselves.
- **Video (optional):** ScreenCaptureKit, display or window, written as H.264/HEVC MP4. Video
  capture is independent from audio capture; a video failure never stops audio.
- Each track is written incrementally to its own file in a crash-safe format (fragmented or
  periodically finalized) so a crash or power loss keeps everything up to the last seconds.
- A single monotonic session clock timestamps all tracks and all transcript segments.
- Capture publishes audio frames on an in-process bus; STT and other consumers subscribe. Slow or
  failed consumers are dropped, never block capture.

### 6.3 Speech-to-text

Pluggable `SttEngine` trait (streaming and batch). v1 engines:

- **Live (default on macOS):** Apple's on-device SpeechAnalyzer/SpeechTranscriber (macOS 26+),
  via TmeeKit. Low latency, no model download. Run separately on the system and mic tracks so the
  mic track is labeled "Me".
- **Post-meeting refinement:** Whisper (large-v3-turbo class) via whisper.cpp with Metal, run on the
  full tracks after stop, replacing live segments with better text and timings. Model downloaded on
  first use with a progress UI. Optional; can be turned off.
- Glossary terms from the folder are passed as recognition hints where the engine supports it.
- Supported meeting languages in v1 are those SpeechTranscriber supports on the device; supported
  translation pairs are those of the configured translation engine (Apple Translation or an LLM).
  Unsupported choices are shown as unavailable rather than failing at runtime. Code-switching
  (mixed-language) meetings are out of scope for v1; one meeting language per recording.

Minimum OS for v1: macOS 26 on Apple Silicon. (Cross-platform engines such as sherpa-onnx or
whisper.cpp streaming are the planned path for Windows and older macOS.)

### 6.4 Diarization

After stop, run local speaker diarization (e.g. sherpa-onnx segmentation + speaker embeddings) on
the system track, producing Speaker 1..N; the mic track is "Me". Speaker embeddings are stored so a
renamed speaker can be suggested in later meetings (suggestion only, never automatic in v1).

### 6.5 Live translation

- Triggered per final segment, with a sliding context window (previous few segments) plus the
  folder's brief and glossary.
- Default zero-config engine: Apple Translation framework (on-device). Optional LLM translation
  through any configured API provider for higher quality. CLI agents are not used for live work.
- If translation fails or lags, captions keep showing the original; failed segments are retried
  after the meeting.

### 6.6 Teams speaker names via Accessibility (spike first)

When enabled and the user has Teams' live transcript or captions open, a reader in
`tmee-platform` watches the Teams window through the macOS Accessibility API and extracts
(speaker, text, approx. time). These are aligned to Tmee's own segments by time and text
similarity to name speakers automatically. If the AX tree is not readable, the fallback is OCR of
the transcript panel region from the screen capture. If neither works reliably, the feature ships
disabled and diarization + manual rename remains the path. This is validated by a spike early in
implementation.

### 6.7 AI providers

- **API key mode:** OpenAI, Anthropic, Google Gemini, Azure OpenAI, and any OpenAI-compatible
  endpoint (covers Ollama, LM Studio, OpenRouter, etc.). Keys live in the macOS Keychain only.
  Every base URL can be changed (gateways, proxies, mirrors); presets only fill it in. Redirects
  are not followed, because they would carry the key along.
- **Subscription mode:** for people who pay for a plan and have no API key. Tmee runs the vendor's
  own CLI agent, signed in with that plan: Claude Code, Codex, Antigravity (which replaced Gemini
  CLI), Cursor, or a custom command. The prompt goes in through stdin, never through arguments. The
  agent runs headless without tools (or read-only), in a new empty directory. Tmee never reads the
  CLI's credentials. API keys and base URLs in the environment are removed from the agent's, so a
  run is never billed to an API account by surprise.
- The two modes are never mixed, and Tmee never switches between them by itself.
- **Per-task routing:** user picks a provider/model for each task: live translation (API only),
  summary, Q&A, live helpers (phase 2).
- Prompts live in versioned templates in the repo; summaries record which provider/model/template
  produced them.

### 6.8 Storage

- The SQLite database always stays in `~/Library/Application Support/Tmee/` (never in a synced
  folder). Media library directory (default `~/Library/Application Support/Tmee/Library`,
  user-changeable, e.g. to an external disk):
  `meetings/<meeting-id>/` containing `system.m4a`, `mic.m4a`, optional `screen.mp4`, and
  `meeting.json` (portable metadata snapshot).
- SQLite database: folders, meetings, speakers, segments (start, end, speaker,
  original text, translation, source engine), summaries, Q&A history, with FTS5 indexes.
- The database is the source of truth; `meeting.json` is rewritten on change so a meeting folder
  stays understandable without the app and the index can be rebuilt from the library if needed.

### 6.9 MCP server

`tmee mcp` (stdio) opens the library read-only and exposes tools: `list_folders`,
`list_meetings` (filter by folder/date), `get_transcript` (with speakers and timestamps, original
and/or translation), `get_summary`, `search` (full text). Setup instructions for Claude Code are
shown in settings.

## 7. Phases

**Phase 1 — usable product (macOS):**
capture (two audio tracks, optional video, crash-safe), menu bar + three modes, meeting reminder
and health warnings, live STT + translation, library with folders/brief/glossary, review window
with synced playback, post-meeting refinement + diarization + speaker rename, summary with
templates, multi-provider AI (API + CLI), settings, English/Chinese UI, export.

**Phase 2 — understanding and agents:**
Q&A on a meeting or a whole folder, MCP server, live helpers in the main window (background/context
explanation, term explanations, suggested questions), Teams speaker names via Accessibility (if the
spike succeeds — may be pulled into phase 1).

**Phase 3 — beyond:**
screen-share understanding from the video (detect links, Confluence pages, diagrams via OCR/vision
models), language-learning features (phrases worth reviewing, per-sentence replay drills),
Windows port.

## 8. Early spikes (throwaway, before or at the start of phase 1)

If spike 1 shows gpui-kit cannot provide the status item or the non-activating always-on-top panel,
implement those pieces natively in `tmee-platform` (AppKit via objc2: `NSStatusItem`, an `NSPanel`
hosting or positioned for the gpui window, window level and collection behavior) while keeping
gpui-kit for all UI content. Switching framework is not the fallback.

1. gpui-kit: status item with no Dock icon, an always-on-top non-activating panel, a second window
   movable to another display; a live-updating virtual list in the panel.
2. Core Audio process tap + mic capture to two files with a shared clock.
3. SpeechAnalyzer streaming from Rust through TmeeKit, latency on real meeting audio.
4. Teams transcript/captions readable via Accessibility.

### Spike results (2026-12-20)

1. **UI — passed.** gpui-kit 1.0 builds without Xcode using the `gpui_platform/runtime_shaders`
   feature (Command Line Tools only). `WindowKind::PopUp` is a non-activating `NSPanel` at pop-up
   level that joins all Spaces: it stays on top, does not steal focus, survives full-screen apps.
   `cx.set_activation_policy(ActivationPolicy::Accessory)` hides the Dock icon. gpui has no status
   item API; an `NSStatusItem` created via `objc2-app-kit` works alongside gpui (fallback from §8
   applied to the status item only).
2. **Audio capture — passed with one required change.** A Core Audio process tap
   (`CATapDescription(stereoGlobalTapButExcludeProcesses:)`, 48 kHz stereo Float32) works, but the
   aggregate device **must be tap-only** (no output sub-device, no main sub-device): with a
   Bluetooth headset (HFP, 16 kHz mono) as the output sub-device the IOProc delivered zero frames.
   Opening a Bluetooth headset's mic forces it into HFP (16 kHz); the mic picker shows which
   devices are Bluetooth and warns about this.
3. **Live STT — passed.** `SpeechTranscriber` (en-US) with
   `reportingOptions: [.volatileResults, .fastResults]` streams word by word; final segments arrive
   ~0.5–1 s after the phrase ends. Negation, rescheduling, names, "Confluence", "API" were all
   correct on a test sentence. It wants 16 kHz mono Int16 input; assets are installed via
   `AssetInventory` on first use.
4. **Rust ↔ Swift — passed.** A SwiftPM static library (`type: .static`) exporting `@_cdecl`
   functions, built by `swift build` from `build.rs` and linked with the Swift runtime from
   `/usr/lib/swift`, works with Command Line Tools only. Swift language mode 5 is used for the kit.
5. **Teams Accessibility — pending** (needs a live Teams meeting).

## 9. Left to the builder

- Rust↔Swift bridging technique; crate boundaries beyond the outline above.
- Exact audio codec/container settings and crash-safe write strategy.
- Choice of diarization models and Whisper model size defaults.
- Rust crates for HTTP providers, MCP (e.g. rmcp), SQLite access, hotkeys, notifications.
- Prompt wording for translation and summary templates (following §5.4 rules).
- App signing, notarization, and update mechanism (e.g. Sparkle) for distribution.
- Open-source license choice is the owner's decision before first release.
