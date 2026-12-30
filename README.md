<div align="center">

<img src="macos/bundle/AppIcon.svg" width="128" height="128" alt="Tmee app icon">

# Tmee

**Follow the conversation in your language. Replay the decisions later.**

A free, open-source **meeting recorder for macOS** with live bilingual captions, optional screen
recording and AI summaries linked to the original audio. Transcription and translation run on your Mac
unless you choose an AI provider for them.

[![Download for macOS](https://img.shields.io/github/v/release/lokielse/tmee?label=Download&logo=apple&color=e34432)](https://github.com/lokielse/tmee/releases/latest)
![macOS 26+](https://img.shields.io/badge/macOS-26%2B-black?logo=apple)
![Apple Silicon](https://img.shields.io/badge/Apple%20Silicon-M1%20or%20later-black)
![Rust](https://img.shields.io/badge/Rust-black?logo=rust)
![Swift](https://img.shields.io/badge/Swift-orange?logo=swift&logoColor=white)
[![CI](https://github.com/lokielse/tmee/actions/workflows/ci.yml/badge.svg)](https://github.com/lokielse/tmee/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)

**[Website](https://tmee.soo.dev/)** · [Install](#install) · [Usage](#usage) · [AI and privacy](#summaries) · [Changelog](CHANGELOG.md)

<img src="site/meeting.png" width="920" alt="A launch planning meeting with an English transcript, Chinese translation and timestamped action items">

</div>

## Why Tmee?

Was Friday the deadline for sending invitations or the day the beta goes live?
When a meeting moves quickly in a second language, a few missed words can change what you take away.

- **During the call**, press **⌃⌥⌘R** to record system audio and your microphone independently of the meeting platform. Keep bilingual captions above your call or record from the menu bar.
- **After the call**, click a timestamp in the summary to hear the exact words behind a decision, or ask what you missed. Export the notes as Markdown or the captions as SRT.
- **Across meetings**, group calls by project and give each folder its own terminology and summary template.

Audio stays on your Mac. Summaries are optional. Choose a local model, a hosted API or a CLI agent you already use.

## Install

Tmee needs macOS 26 or later on a Mac with Apple Silicon.

1. Download the `.dmg` from [Releases](https://github.com/lokielse/tmee/releases/latest), open it and
   drag Tmee to Applications.
2. Open Tmee. It isn't notarized by Apple, so macOS blocks it the first time: go to System Settings →
   Privacy & Security, scroll down and click "Open Anyway".
3. Look for the icon in the menu bar; Tmee has no Dock icon while its windows are closed.

To update, quit Tmee and replace it with the new version. Your recordings are kept. Tmee tells you
when there is one: in its menu, in Settings → General and with one notification that opens the
release's page. It downloads and installs nothing by itself.

## Usage

Make sure everyone agrees to the recording and follow your workplace policy.

<p align="center">
  <img src="site/captions.png" width="650" alt="Floating captions showing Chinese translations above the original English">
</p>


Start and stop from the menu bar icon or with ⌃⌥⌘R. ⌃⌥⌘P pauses a recording and goes on with it;
⌃⌥⌘R stops it, paused or not. While recording you can switch views at any time without affecting
the recording:

- **Menu bar only:** the icon shows the elapsed time; no window, no Dock icon.
- **Main window:** "Show Main Window" opens the live transcript. When the recording ends it goes on
  to the meeting's page with the transcript and playback.
- **Captions:** "Show Captions" toggles a small panel that stays on top of other apps.

"When Recording Starts" chooses which of them opens by itself (captions by default).

In the main window, **Assistant** opens help with the meeting beside the live transcript, for when
you lost the thread or do not know a word:

- **Catch up** says what is being talked about right now and what led to it.
- **Terms** lists the acronyms, names and jargon of the last few minutes, each with what it means
  here. The folder's glossary comes first; what the model explains from its own knowledge is marked.
- **Questions** suggests what you could ask now, worded in the language of the meeting so that you
  can say it, with a line in your language about what it asks.

A helper reads the transcript when you click its button, and again when you click **Update**;
nothing is written by itself. The help is in your language and is not kept: it is gone when the
recording ends. It needs a provider, see [Choose a provider](#choose-a-provider).

The transcript calls what your microphone hears "Me" and what your Mac plays "Others". Without
headphones the microphone also hears the others. macOS removes most of that; a line of yours that
only repeats what the others say at that moment is left out of the transcript, and a caption that
showed it is taken back.

Languages apply to the next recording:

- **Meeting Language** is what is spoken. Choosing one marked "— download" downloads its speech
  model; Tmee notifies you when it is ready.
- **Translate To** is your language (by default the first one in macOS), or Off. Languages marked
  "— download in System Settings" have to be downloaded first in System Settings → General →
  Language & Region → Translation Languages. Nothing is translated when both languages are the same.
- **Live Transcript** turns transcribing while recording off; you can still transcribe a meeting
  later from its page.

A folder can have its own meeting language, set in its Folder Settings: recordings saved to that
folder are in it, and the Meeting Language menu shows it instead of a choice.

The same choices are in Settings (⌘,) → General, with the reminder to record and where the
recordings are kept. Click a shortcut there and press other keys to change ⌃⌥⌘R or ⌃⌥⌘P; the two
cannot have the same keys.

Tmee itself speaks English and Simplified Chinese (简体中文). It starts in the language of your
macOS; **App language** in Settings → General chooses the other one, from the next time Tmee is
opened. This is the language of the menus and windows only: the languages of a meeting are the
ones chosen above.

A recording is named after the time it starts at, and after the meeting app that is using the
microphone then (Teams, Zoom, Webex or FaceTime): "Zoom meeting 2026-12-20 14:03". Right-click a
meeting in the library to rename it, and drag it onto a folder in the sidebar to move it there
(or choose **Move to** in the same menu).

### Where the recordings are

The audio and video of your meetings are files in `~/Library/Application Support/Tmee/Library`.
Settings → General → **Recordings** shows the folder and moves them to another one, for example on
an external disk:

- **Change…** asks for a folder. Tmee makes a folder `Tmee` in it, copies the recordings there,
  compares each copy with its original byte for byte, and only then uses the new folder. When
  anything goes wrong on the way (the disk fills up or is pulled out, a copy differs), Tmee says so
  and the recordings stay where they were.
- Tmee removes nothing. The originals stay in the old folder until you remove them yourself, and
  Settings says where they are.
- While the copy runs no recording starts and the main window stays closed. A move does not start
  while Tmee records, saves a recording, or works on a transcript or a summary.
- Titles, transcripts and summaries are in a database that always stays in
  `~/Library/Application Support/Tmee`.

When the folder is not there as Tmee opens (its disk is not connected), Tmee asks what to do
instead of starting with an empty folder. Connect the disk and choose **Try Again**, or choose
**Use the Default Folder** to go on without the earlier recordings: their meetings keep their
transcripts and summaries, and play again once you choose their folder again under Recordings,
which also copies to it what you recorded in the meantime.

Your choices are in `~/Library/Application Support/Tmee/settings.json`. When that file is there and
can't be read, Tmee asks before it starts: repair the file and choose **Try Again**, or choose
**Go On** to keep what can still be read of it. The file itself is kept as
`settings-unreadable.json`.

## Review a recording

Use **Search** in the sidebar to find words or phrases in the original transcript or translation
across all folders. Select a result to play from that sentence. Search shows the first 100 matches,
starting with the newest meetings.

Under the playback slider, a thin band shows who talks when, in the colors the transcript gives
the speakers: drag the slider to a color to hear that person.

A screen recording plays above the transcript, in step with the sound: play, pause, change speed
or jump to a transcript line as usual, or click the video to play and pause. **Hide video** in the
player bar puts it away (for the next meetings too, until you show it again), and the button in
the video's corner opens it in a window of its own, which can be as large as a screen.

Open **Review** on a saved meeting to process it on your Mac.

- **Identify speakers** groups voices in the system audio, or in the room for a mic-only recording.
  Each line is assigned to the voice with the most overlap. Use **Rename** in the same menu to
  label all of that speaker’s lines. Tmee remembers what a speaker you named sounds like: when a
  voice in a later meeting is similar, the menu offers **Rename Speaker 2 to Priya (similar
  voice)**, and the rename dialog offers the name under **Sounds like**. A name is only offered,
  never given by itself; recent names are shortcuts as well. Running identification again resets
  the names. To run it before automatic summaries on future
  recordings with a transcript, enable **Identify speakers after recording** in the menu bar.
- **Refine with Whisper Turbo** transcribes saved audio again with multilingual Whisper large-v3-turbo
  and refreshes translations if enabled. It gets more names, terms and quiet first words right than
  the live transcript. **Refine with Whisper Small** is two to three times faster and good with clear
  speech. Check names and technical terms before relying on the new transcript.
- **Restore previous transcript** swaps the current transcript with the last version saved before
  identification or refinement. Regenerate an existing summary to reflect edits.

To refine every new recording by itself, choose a model under **Settings → General → Refinement**.
When a recording ends, Tmee then transcribes it again with that model, identifies the speakers if
that is turned on, and writes the summary if that is turned on, in this order. This also gives a
transcript to recordings made with **Live Transcript** off. Tmee never downloads a Whisper model
for this by itself: until you have refined one meeting with the model from its **Review** menu,
which downloads it, new recordings are left as they are, and Settings says so.

The first use downloads [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.4)
and the selected models from GitHub, up to 64 MB for speaker identification (pyannote and WeSpeaker),
595 MB for refinement with Whisper Turbo or 670 MB with Whisper Small (each with Silero VAD). Turbo
needs about 2.5 GB of memory while it runs. Tmee verifies SHA-256 checksums and caches the
files in `~/Library/Application Support/Tmee/review-models`. Processing works offline after setup.
These downloads are optional. Recordings stay on your Mac, and so does what speakers sound like:
identification keeps a voiceprint (a list of numbers, not audio) of each speaker in your library,
to recognise a named speaker in later meetings. It is deleted with the meeting.

The meeting's page shows how far a download is. **Cancel** stops it, and the next run continues
where it stopped instead of starting over. Identification and refinement can be cancelled while they
run as well; the transcript then stays as it was.

## Summaries

A meeting's page has a summary next to the transcript: decisions, your tasks, others' tasks and open
questions, written in your language. Each item links to the sentence it comes from; click the time to
hear it.

### Ask about a meeting

**Ask**, next to the summary, answers questions about the meeting from its transcript: what was decided
about a topic, who took a task, what a term meant. An answer links to the sentences it rests on, like
the summary, and a follow-up question is understood together with the last ones.

A folder has an **Ask** button too, next to its name. A question there is answered from the transcripts
of the folder's meetings: what was agreed about a topic over the last weeks, what is still open, who
said they would do something. Each link in the answer names the day and the time, and a click opens
that meeting at the sentence. Tmee reads the newest meetings, as many as fit in one question to the
model, and says under the answer when it could not read them all.

### Choose a provider

Open Settings (⌘,) → AI and click **Add**.

<p align="center">
  <img src="site/ai.png" width="480" alt="Tmee AI settings with Ollama selected and automatic summaries off">
</p>


- **Subscription:** a command line agent you already use and are signed in to: Claude Code, Codex,
  Antigravity, Cursor or a command of your own. It runs on your plan, in an
  empty folder, and API keys in your environment are not passed on to it. Tmee switches the agents'
  tools off as far as they allow it: Claude Code and Antigravity get none, Codex runs in its
  read-only sandbox without a shell. Cursor runs in its read-only "ask" mode, in which it can still
  read files on your Mac. A command of your own is up to you.
- **API key:** Anthropic, OpenAI, Google Gemini, Azure OpenAI, OpenRouter or any OpenAI-compatible
  service. Ollama and LM Studio run on your Mac and need no key.

The base URL of every provider can be changed, for example to use a gateway.

### Translate with a provider

macOS translates on your Mac, one sentence at a time. **Translation uses**, in the same settings,
gives the captions to one of your API key providers instead. The model reads the folder's brief and
glossary and the last few sentences with each new one, so names and technical terms come out the way
your team writes them, and every language can be chosen without a download.

Each sentence is one request while people talk: choose a small, fast model. Ollama and LM Studio
keep the translation on your Mac. Agents are not offered, because starting one for every sentence is
too slow for captions.

If the provider stops answering, the captions go on with the original text and Tmee says why. The
sentences it missed are translated when you open the meeting afterwards. Tmee does not go back to
macOS by itself.

### What leaves your Mac?

Only the text of the transcript is sent, together with the title, your name and the folder's
settings, and only to the provider you chose: when you press Summarize, when you ask a question, or
after each meeting if you turn automatic summaries on (they are off by default). A question is sent
with the last three questions about that meeting and their answers. A question about a folder is sent
with the transcripts, titles and dates of the folder's newest meetings and the last three questions
about that folder. Questions go to the provider of summaries unless you choose another one for them.
A click on one of the assistant's helpers during a recording sends what was said so far (in a long
meeting about the last two hours of it) with the title, your name and the folder's brief and
glossary; the assistant uses the provider of questions unless you choose another one for it.
Tmee never switches to another provider by itself.

A provider you chose for translation gets every sentence of a recording as it is said, with the
folder's brief and glossary and the four sentences before it with their translations. It gets
nothing while translation is off, or while macOS translates.

Once a day Tmee asks GitHub which version of Tmee is the newest. The request says nothing about you,
your Mac or your meetings. Turn it off with **Check for updates automatically** in Settings → General.

API keys are kept in the macOS Keychain. If you build Tmee yourself, macOS may ask for access to them
again after each build, because the app's signature changes.

Folder Settings (in a folder's menu) describe a project once for all its meetings: what it is about,
names and terms, the language that is spoken, and which summary template to use. Write your own
templates in Settings.

## Export

"Export" on a meeting's page saves it as Markdown (summary and transcript) or as SRT subtitles with
the original text, the translation or both.

## Use your meetings from an AI agent (MCP)

Tmee includes a read-only [MCP](https://modelcontextprotocol.io) server, so agents such as Claude Code
can browse and search your library. It runs on stdio from the app itself and never changes anything.
Tools: `list_folders`, `list_meetings` (optionally in one folder), `get_transcript` (speakers,
timestamps, original and/or translation), `get_summary` and `search` (full text).

Settings (⌘,) → MCP shows what to give an agent, with the place your Tmee is in and a button that
copies it. With Claude Code, run once in Terminal:

```sh
claude mcp add --scope user tmee -- /Applications/Tmee.app/Contents/MacOS/Tmee mcp
```

`--scope user` adds Tmee for all your projects; without it, for the folder you are in only. Other
agents take the same command in their JSON configuration:

```json
{
  "mcpServers": {
    "tmee": {
      "command": "/Applications/Tmee.app/Contents/MacOS/Tmee",
      "args": ["mcp"]
    }
  }
}
```

It reads the library in `~/Library/Application Support/Tmee`. Point it at another data directory with
`--data-dir <dir>` or the `TMEE_DATA_DIR` environment variable. Tmee doesn't have to be running.

## Development

- Requires macOS 26+ on Apple Silicon with the Command Line Tools (`xcode-select --install`); full Xcode is not needed.
- Install Rust via [rustup](https://rustup.rs); the pinned toolchain is picked up from `rust-toolchain.toml`.
- `cargo build --workspace` builds the `TmeeKit` Swift package (`macos/TmeeKit`) and links it into `tmee-capture`.
- `cargo test --workspace` runs the test suite.
- `cargo clippy --workspace --all-targets -- -D warnings` has to pass too.
- `scripts/bundle-macos.sh [--release]` builds `Tmee.app` in `target/debug` or `target/release`.
- `scripts/release/package-macos.sh` builds the disk image of a release in `target/dist`. It needs
  [cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install cargo-about --locked --features cli`)
  to collect the licenses of the dependencies, and fails on a license that `about.toml` doesn't accept.

### Website

Run `python3 -m http.server 8000 --directory site` and open <http://localhost:8000>.
The Pages workflow publishes `site/` when it changes on `main`. Select **GitHub Actions**
under **Settings → Pages → Build and deployment**. You can also run the workflow manually.

### CI and releases

CI runs clippy and the tests on every pull request and every push to `main`, and keeps a disk image as
a build artifact. Tests that need permissions, audio devices or speech recognition don't run there.

Releases are made by [release-please](https://github.com/googleapis/release-please) from the
[Conventional Commits](https://www.conventionalcommits.org/) on `main`:

- `fix: …` raises the patch version and `feat: …` the minor version. Before 1.0, a breaking change
  (`feat!: …`) also raises the minor version. `docs:`, `ci:`, `chore:`, `refactor:` and `test:` don't
  make a release.
- Merge pull requests by squashing, with a pull request title in that form: it becomes the commit message.
- release-please keeps a pull request open with the next version and `CHANGELOG.md`. Merging it creates
  the tag and a draft release. The release is published once the tests have passed and the disk image
  is attached. If that fails, the draft stays hidden: re-run the failed jobs.

The repository needs "Allow GitHub Actions to create and approve pull requests" (Settings → Actions →
General).

Releases are signed with the certificate in the repository secrets `SIGNING_CERT_P12` (Base64) and
`SIGNING_CERT_PASSWORD`. A self-signed certificate is enough for macOS to recognize updates as the same
app and keep its permissions; `scripts/release/create-signing-certificate.sh` creates one. Without the
secrets, releases are ad-hoc signed and macOS asks for all permissions again after each update.

## License

Copyright 2026 lokielse. Licensed under the [Apache License, Version 2.0](LICENSE).
