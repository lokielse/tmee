# tmee

A menu bar app for macOS that records meetings and shows a live transcript with translation.
Speech recognition and translation run on your Mac; audio never leaves it.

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

## Development

- Requires macOS 26+ on Apple Silicon with the Command Line Tools (`xcode-select --install`); full Xcode is not needed.
- Install Rust via [rustup](https://rustup.rs); the pinned toolchain is picked up from `rust-toolchain.toml`.
- `cargo build --workspace` builds the `TmeeKit` Swift package (`macos/TmeeKit`) and links it into `tmee-capture`.
- `cargo test --workspace` runs the test suite.
