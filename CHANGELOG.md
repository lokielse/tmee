# Changelog

## [0.11.0](https://github.com/lokielse/tmee/compare/v0.10.2...v0.11.0) (2026-12-30)


### Features

* show how far a refinement and the speaker identification are ([#61](https://github.com/lokielse/tmee/issues/61)) ([98659ec](https://github.com/lokielse/tmee/commit/98659ec6ac960c8c9baf09b006e349802fc26256))


### Bug Fixes

* keep the first word of a sentence when a transcript is refined ([#63](https://github.com/lokielse/tmee/issues/63)) ([d4ec3c7](https://github.com/lokielse/tmee/commit/d4ec3c7f4860cca93838c092bc266dcb8ec01fb3))
* suggest a different file name for bilingual subtitles ([#60](https://github.com/lokielse/tmee/issues/60)) ([4b37970](https://github.com/lokielse/tmee/commit/4b3797082c941531c1f9367401ec995a1136f043))
* translate a refined transcript before telling its speakers apart ([#62](https://github.com/lokielse/tmee/issues/62)) ([a4cb62d](https://github.com/lokielse/tmee/commit/a4cb62d52a8a966e3b28dc3d6d991fb30b05fcf0))

## [0.10.2](https://github.com/lokielse/tmee/compare/v0.10.1...v0.10.2) (2026-12-30)


### Bug Fixes

* identify the speakers of a long meeting three times faster ([#59](https://github.com/lokielse/tmee/issues/59)) ([028f95b](https://github.com/lokielse/tmee/commit/028f95bb56197cd0f3aa3b2187b7f6714bd3c3fd))
* keep long times and unfinished lines aligned in the transcript ([#58](https://github.com/lokielse/tmee/issues/58)) ([00eb90a](https://github.com/lokielse/tmee/commit/00eb90a2099d984e5b5c6c744a1af31d167c558c))
* make speaker names and warnings readable in the light appearance ([#56](https://github.com/lokielse/tmee/issues/56)) ([e7ebea6](https://github.com/lokielse/tmee/commit/e7ebea6270dbf5bae8fa9993c50f8df818fd314d))
* show what Settings asks and say which folder a recording is missing from ([#55](https://github.com/lokielse/tmee/issues/55)) ([545b818](https://github.com/lokielse/tmee/commit/545b818ae6e4798fb3aef7f3e60225d9e67654bc))
* tell speakers apart by color and say what a refinement could not do ([#54](https://github.com/lokielse/tmee/issues/54)) ([4c66b60](https://github.com/lokielse/tmee/commit/4c66b6068b8df4999bc12986897efa4698e2c3f6))

## [0.10.1](https://github.com/lokielse/tmee/compare/v0.10.0...v0.10.1) (2026-12-30)


### Bug Fixes

* ask before going on without a settings file that cannot be read ([#46](https://github.com/lokielse/tmee/issues/46)) ([682b09f](https://github.com/lokielse/tmee/commit/682b09fdb6370e1dea3d9678d0a0d2b6eab4e0cb))
* keep a dialog open when Enter has nothing to do ([#51](https://github.com/lokielse/tmee/issues/51)) ([c0beeea](https://github.com/lokielse/tmee/commit/c0beeeabe877bed51888c5b7439d3ce6f269e39f))
* keep the first words while the speech model loads ([#53](https://github.com/lokielse/tmee/issues/53)) ([c2c44c6](https://github.com/lokielse/tmee/commit/c2c44c601688dd3b592220b098b2d99d8633cd1a))
* refine what the microphone recorded ([#48](https://github.com/lokielse/tmee/issues/48)) ([7e78d09](https://github.com/lokielse/tmee/commit/7e78d09d03c9b1d9da44a6881903ffb495c99d24))
* save a speaker's name with Enter ([#49](https://github.com/lokielse/tmee/issues/49)) ([80c46d9](https://github.com/lokielse/tmee/commit/80c46d9cc18c7d24c7e1fbd0a7dc658d57ce62a7))
* show when a line after a silence was said ([#50](https://github.com/lokielse/tmee/issues/50)) ([7f3ab49](https://github.com/lokielse/tmee/commit/7f3ab49d32760dc635541f0af8589b1208fc9ef5))
* wrap long lines in the live transcript ([#52](https://github.com/lokielse/tmee/issues/52)) ([3b5a32d](https://github.com/lokielse/tmee/commit/3b5a32d5d1d8e9c622f079a76c2596319c7c3993))

## [0.10.0](https://github.com/lokielse/tmee/compare/v0.9.0...v0.10.0) (2026-12-30)


### Features

* move the recordings to another folder ([#43](https://github.com/lokielse/tmee/issues/43)) ([85ba5cc](https://github.com/lokielse/tmee/commit/85ba5cc0ecd60cbbecf0a2c6711e4968d70eb929))


### Bug Fixes

* refuse a move to the folder the recordings are already in under another name ([#45](https://github.com/lokielse/tmee/issues/45)) ([1660270](https://github.com/lokielse/tmee/commit/16602702dee16195c482b3d11aab68575b64185d))

## [0.9.0](https://github.com/lokielse/tmee/compare/v0.8.0...v0.9.0) (2026-12-30)


### Features

* drag meetings onto folders and show who talks when under the slider ([#39](https://github.com/lokielse/tmee/issues/39)) ([36b8625](https://github.com/lokielse/tmee/commit/36b86254d1b8164f9a657dcc8b00c8e421a19631))
* pause and resume a recording with a shortcut of its own ([#40](https://github.com/lokielse/tmee/issues/40)) ([1fea880](https://github.com/lokielse/tmee/commit/1fea8804154495edf99fdfc8de1cddc5b7a69183))
* play a screen recording above the transcript ([#41](https://github.com/lokielse/tmee/issues/41)) ([c6d9855](https://github.com/lokielse/tmee/commit/c6d985535a459425067decd12e0d84df7784a0d1))
* refine new recordings by themselves with a model that is installed ([#37](https://github.com/lokielse/tmee/issues/37)) ([3849966](https://github.com/lokielse/tmee/commit/38499669d388924818c16618e614dfe09c828553))
* show how to give an agent the meetings in Settings ([#42](https://github.com/lokielse/tmee/issues/42)) ([fa01e4a](https://github.com/lokielse/tmee/commit/fa01e4a378a6e0516d0d0dec7f9bc7a39c624797))

## [0.8.0](https://github.com/lokielse/tmee/compare/v0.7.0...v0.8.0) (2026-12-29)


### Features

* ask about the meetings of a folder ([#32](https://github.com/lokielse/tmee/issues/32)) ([0475c6b](https://github.com/lokielse/tmee/commit/0475c6b18c1815a52731c01887bd9c72860ee408))
* help with a meeting while it is going on ([#36](https://github.com/lokielse/tmee/issues/36)) ([38758ba](https://github.com/lokielse/tmee/commit/38758ba3d6438b570b1645422d5533053d4be625))
* suggest the name of a speaker who sounds like one you named ([#34](https://github.com/lokielse/tmee/issues/34)) ([4bdea5c](https://github.com/lokielse/tmee/commit/4bdea5c445f742f67310d80868d92a65e060c988))


### Bug Fixes

* keep default speaker names out of the recent names ([#35](https://github.com/lokielse/tmee/issues/35)) ([7690b2e](https://github.com/lokielse/tmee/commit/7690b2e554342fd808a480cfd537586be922b227))

## [0.7.0](https://github.com/lokielse/tmee/compare/v0.6.0...v0.7.0) (2026-12-29)


### Features

* speak Simplified Chinese ([#30](https://github.com/lokielse/tmee/issues/30)) ([f5178b0](https://github.com/lokielse/tmee/commit/f5178b01c8696b0f17c4ea5ea6f4143a28942a2e))

## [0.6.0](https://github.com/lokielse/tmee/compare/v0.5.0...v0.6.0) (2026-12-29)


### Features

* let a folder have its own meeting language ([#28](https://github.com/lokielse/tmee/issues/28)) ([03d1886](https://github.com/lokielse/tmee/commit/03d18869b3e69e3f2841ad689b669326f2f8e5ce))
* name a recording after the meeting app that is using the microphone ([#27](https://github.com/lokielse/tmee/issues/27)) ([7774805](https://github.com/lokielse/tmee/commit/777480515830558b159017f8e59fa230454ff74d))
* refine transcripts with Whisper Turbo ([#26](https://github.com/lokielse/tmee/issues/26)) ([b2bf710](https://github.com/lokielse/tmee/commit/b2bf71027e0ee61ed48eeecb20f1ea370e5d7729))
* tell when a newer version of Tmee is available ([#23](https://github.com/lokielse/tmee/issues/23)) ([39b4549](https://github.com/lokielse/tmee/commit/39b4549a5550854f3541a9f5fc57ebdabf20ad23))

## [0.5.0](https://github.com/lokielse/tmee/compare/v0.4.0...v0.5.0) (2026-12-29)


### Features

* leave what the microphone repeats of the others out of the transcript ([#24](https://github.com/lokielse/tmee/issues/24)) ([f4f9d46](https://github.com/lokielse/tmee/commit/f4f9d46c5323ccc1e0c5c040fb694c8aa1a056df))
* show the progress of review downloads and let them be cancelled ([#21](https://github.com/lokielse/tmee/issues/21)) ([b6b1495](https://github.com/lokielse/tmee/commit/b6b1495a44f04b7f5a676577c8875b4a48b33e2e))
* translate with a chosen AI provider ([#20](https://github.com/lokielse/tmee/issues/20)) ([6aaf0a0](https://github.com/lokielse/tmee/commit/6aaf0a02e1609b3d931a948112155a7bbe957d1b))


### Bug Fixes

* do not take free space that macOS cannot tell for a full disk ([#25](https://github.com/lokielse/tmee/issues/25)) ([8bdc7e0](https://github.com/lokielse/tmee/commit/8bdc7e04db34231ab8caf0d903aa0deb4d4595e6))

## [0.4.0](https://github.com/lokielse/tmee/compare/v0.3.0...v0.4.0) (2026-12-29)


### Features

* add a read-only MCP server ([#15](https://github.com/lokielse/tmee/issues/15)) ([85b3ac8](https://github.com/lokielse/tmee/commit/85b3ac89bdd813c43a92b829f85856ff251ca5d1))
* add general settings with a changeable recording shortcut ([#19](https://github.com/lokielse/tmee/issues/19)) ([6f3ae68](https://github.com/lokielse/tmee/commit/6f3ae68eb8618efae5c4821a890ec6db442029a6))
* ask questions about a meeting ([#17](https://github.com/lokielse/tmee/issues/17)) ([91b7aba](https://github.com/lokielse/tmee/commit/91b7aba6e33a9dacd0d1ed0bf451f9073e348f3f))


### Bug Fixes

* explain why a transcript could not be restored or replaced ([#14](https://github.com/lokielse/tmee/issues/14)) ([8dbd386](https://github.com/lokielse/tmee/commit/8dbd3868f500d25f1589d0669c6c8bc85b3bff69))
* show the icon of the back 10 seconds button ([#18](https://github.com/lokielse/tmee/issues/18)) ([516b63f](https://github.com/lokielse/tmee/commit/516b63fff43561d046dc97d21c4cafed8a7dc815))

## [0.3.0](https://github.com/lokielse/tmee/compare/v0.2.1...v0.3.0) (2026-12-22)


### Features

* identify speakers, refine transcripts and search synchronized recordings ([#12](https://github.com/lokielse/tmee/issues/12)) ([13444b6](https://github.com/lokielse/tmee/commit/13444b62566e4820754afab59c65ee3a91472302))

## [0.2.1](https://github.com/lokielse/tmee/compare/v0.2.0...v0.2.1) (2026-12-21)


### Bug Fixes

* request microphone access and keep permission controls visible ([#10](https://github.com/lokielse/tmee/issues/10)) ([87eba33](https://github.com/lokielse/tmee/commit/87eba332a1be7de5aec6171af22122199e5c1c56))

## [0.2.0](https://github.com/lokielse/tmee/compare/v0.1.0...v0.2.0) (2026-12-21)


### Features

* add an app icon ([#5](https://github.com/lokielse/tmee/issues/5)) ([08b988e](https://github.com/lokielse/tmee/commit/08b988ea938810733bcf50326f5d938259c11bc7))

## 0.1.0 (2026-12-21)


### Features

* export meetings as Markdown and SRT ([f387185](https://github.com/lokielse/tmee/commit/f38718552c0513b449c4f2437448a4b0f4f40f4c))
* organize meetings in folders with their own context ([f387185](https://github.com/lokielse/tmee/commit/f38718552c0513b449c4f2437448a4b0f4f40f4c))
* record meetings with system audio, microphone and optional screen ([f387185](https://github.com/lokielse/tmee/commit/f38718552c0513b449c4f2437448a4b0f4f40f4c))
* summarize meetings with a CLI agent subscription or an API key ([f387185](https://github.com/lokielse/tmee/commit/f38718552c0513b449c4f2437448a4b0f4f40f4c))
* transcribe and translate live on the Mac, in the main window or as captions ([f387185](https://github.com/lokielse/tmee/commit/f38718552c0513b449c4f2437448a4b0f4f40f4c))
