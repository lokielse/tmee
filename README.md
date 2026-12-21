# tmee

A menu bar app for macOS that records meetings, shows a live transcript with translation and
summarizes them with the AI service of your choice. Speech recognition and translation run on your
Mac; audio never leaves it.

## Usage

Start and stop from the menu bar icon or with ⌃⌥⌘R. While recording you can switch views at any
time without affecting the recording:

- **Menu bar only:** the icon shows the elapsed time; no window, no Dock icon.
- **Main window:** "Show Main Window" opens the live transcript. When the recording ends it goes on
  to the meeting's page with the transcript and playback.
- **Captions:** "Show Captions" toggles a small panel that stays on top of other apps.

"When Recording Starts" chooses which of them opens by itself (captions by default).

Languages apply to the next recording:

- **Meeting Language** is what is spoken. Choosing one marked "— download" downloads its speech
  model; Tmee notifies you when it is ready.
- **Translate To** is your language (by default the first one in macOS), or Off. Languages marked
  "— download in System Settings" have to be downloaded first in System Settings → General →
  Language & Region → Translation Languages. Nothing is translated when both languages are the same.
- **Live Transcript** turns transcribing while recording off; you can still transcribe a meeting
  later from its page.

## Summaries

A meeting's page has a summary next to the transcript: decisions, your tasks, others' tasks and open
questions, written in your language. Each item links to the sentence it comes from; click the time to
hear it.

Choose what writes summaries in Settings (⌘,):

- **Subscription:** a command line agent you already use and are signed in to: Claude Code, Codex,
  Antigravity, Cursor or a command of your own. It runs on your plan, in an
  empty folder, and API keys in your environment are not passed on to it. Tmee switches the agents'
  tools off as far as they allow it: Claude Code and Antigravity get none, Codex runs in its
  read-only sandbox without a shell. Cursor runs in its read-only "ask" mode, in which it can still
  read files on your Mac. A command of your own is up to you.
- **API key:** Anthropic, OpenAI, Google Gemini, Azure OpenAI, OpenRouter or any OpenAI-compatible
  service. Ollama and LM Studio run on your Mac and need no key.

The base URL of every provider can be changed, for example to use a gateway.

Only the text of the transcript is sent, together with the title, your name and the folder's
settings, and only to the provider you chose: when you press Summarize, or after each meeting if you
turn that on (it is off by default). Tmee never switches to another provider by itself.

API keys are kept in the macOS Keychain. If you build Tmee yourself, macOS may ask for access to them
again after each build, because the app's signature changes.

Folder Settings (in a folder's menu) describe a project once for all its meetings: what it is about,
names and terms, and which summary template to use. Write your own templates in Settings.

## Export

"Export" on a meeting's page saves it as Markdown (summary and transcript) or as SRT subtitles with
the original text, the translation or both.

## Development

- Requires macOS 26+ on Apple Silicon with the Command Line Tools (`xcode-select --install`); full Xcode is not needed.
- Install Rust via [rustup](https://rustup.rs); the pinned toolchain is picked up from `rust-toolchain.toml`.
- `cargo build --workspace` builds the `TmeeKit` Swift package (`macos/TmeeKit`) and links it into `tmee-capture`.
- `cargo test --workspace` runs the test suite.

## License

Copyright 2026 lokielse. Licensed under the [Apache License, Version 2.0](LICENSE).
