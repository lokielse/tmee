// C ABI between Rust (tmee-capture) and the TmeeKit Swift static library.
// Single source of truth: crates/tmee-capture/src/macos/ffi.rs mirrors this file.
#ifndef TMEEKIT_H
#define TMEEKIT_H

#include <stdbool.h>
#include <stdint.h>

// Returns the ABI version of the linked TmeeKit (currently 1).
uint32_t tmee_kit_abi_version(void);

// ---- Audio capture ----

// Error codes written to `*err` by the start functions.
#define TMEE_OK 0
#define TMEE_ERR_PERMISSION 1
#define TMEE_ERR_DEVICE_UNAVAILABLE 2
#define TMEE_ERR_OTHER 3
#define TMEE_ERR_UNSUPPORTED 4
#define TMEE_ERR_NOT_INSTALLED 5
#define TMEE_ERR_UNAVAILABLE 6

// Receives converted audio: float32 interleaved, `frames` frames of `channels` samples.
// `sample_rate`/`channels` always equal the capture's fixed format (system: 48000 Hz stereo,
// mic: 48000 Hz mono). `host_time_ns` is on the CLOCK_UPTIME_RAW nanosecond timeline.
// Invoked from a non-realtime thread, never concurrently for one capture, and never after
// `tmee_capture_stop` for that capture has returned. `interleaved` is only valid during the call.
typedef void (*tmee_audio_cb)(void *ctx, uint64_t host_time_ns, const float *interleaved,
                              uint32_t frames, uint32_t channels, uint32_t sample_rate);

// Opaque capture handle; NULL on failure.
typedef void *tmee_handle;

// System audio via a global process tap (excluding this process) on a tap-only aggregate device.
tmee_handle tmee_system_audio_start(tmee_audio_cb cb, void *ctx, int32_t *err);

// 0 = not determined, 1 = authorized, 2 = denied, 3 = restricted.
int32_t tmee_mic_permission(void);
// Does not start capture. Calls done(ctx) exactly once on an unspecified queue.
void tmee_request_mic_permission(void (*done)(void *ctx), void *ctx);

// Microphone via AVAudioEngine. `device_uid` NULL = system default input.
// `voice_processing` enables echo cancellation (other-audio ducking at minimum).
tmee_handle tmee_mic_start(const char *device_uid, bool voice_processing,
                           tmee_audio_cb cb, void *ctx, int32_t *err);

// Stops a capture (audio or video), then releases the handle and all OS resources (aggregate
// device, tap, engine, stream). Video: finishes the MP4 file before returning.
// Idempotent: stopping an already stopped (or NULL) handle is a no-op.
void tmee_capture_stop(tmee_handle h);

// ---- Devices ----

// JSON array of {"uid","name","is_bluetooth","is_default"} for every input device.
// Free with tmee_string_free.
char *tmee_list_input_devices(void);
void tmee_string_free(char *s);

// ---- Video ----

// Target kinds for tmee_video_start.
#define TMEE_TARGET_DISPLAY 0
#define TMEE_TARGET_WINDOW 1

// JSON array of {"kind":"display"|"window","id":u32,"title":str,"app":str}. Displays (CGDirectDisplayID)
// are always listed; windows (CGWindowID) only with Screen Recording permission.
// Free with tmee_string_free.
char *tmee_list_capture_targets(void);

// Records a display (Tmee's own windows excluded) or a single window to an H.264 MP4 at `out_path`
// (overwritten; discarded if no frame was ever written): 15 fps, cursor shown, no audio, movie fragments every 2 s so the file stays
// playable if the process dies. NULL on failure with `*err` set (TMEE_ERR_PERMISSION when Screen
// Recording is not granted, TMEE_ERR_DEVICE_UNAVAILABLE when the target does not exist).
// Stop with tmee_capture_stop.
tmee_handle tmee_video_start(uint8_t kind, uint32_t id, const char *out_path, int32_t *err);

// 0 while recording; otherwise the error code of the failure that ended it (stream stopped,
// encoder error). Also TMEE_ERR_OTHER for an unknown or stopped handle.
int32_t tmee_video_status(tmee_handle h);

// Pauses or resumes a video capture. While paused no frame is written; the paused time is cut from
// the file (later frames are shifted back), matching the audio writers' pause. No-op for an unknown
// or stopped handle.
void tmee_video_set_paused(tmee_handle h, bool paused);

// Host time (CLOCK_UPTIME_RAW ns, same basis as tmee_audio_cb) of the file's time zero: its first
// written frame, pause-adjusted. 0 while no frame was written, or for an unknown/stopped handle.
uint64_t tmee_video_first_frame_host_ns(tmee_handle h);

// Playable duration of a media file in milliseconds, -1 if missing or unreadable.
int64_t tmee_media_duration_ms(const char *path);

// ---- Disk ----

// Bytes available for important writes on the volume holding `path` (an existing file or
// directory), purgeable space included (URLResourceValues.volumeAvailableCapacityForImportantUsage;
// statvfs's f_bavail leaves APFS purgeable space out). -1 on error.
int64_t tmee_volume_available_bytes(const char *path);

// ---- Mic usage ----

// JSON array of the bundle IDs (deduplicated) of other processes with an active audio input
// (kAudioProcessPropertyIsRunningInput), excluding this process. Helper processes report their own
// IDs, e.g. "com.google.Chrome.helper". "[]" on failure. Free with tmee_string_free.
char *tmee_processes_using_mic(void);

// ---- Encode ----

// Encodes a 16-bit PCM CAF (finished, or with a -1 data size from a crash) to AAC in an M4A at
// `dst_m4a` (replaced), keeping sample rate and channel count, at `bitrate` bits/s. Synchronous;
// call it off the main thread. TMEE_OK on success; otherwise TMEE_ERR_OTHER and no file at `dst_m4a`.
int32_t tmee_encode_aac(const char *src_caf, const char *dst_m4a, uint32_t bitrate);

// ---- Notifications ----

// Receives the user's choice of a notification action button: the notification id and the
// action id given to tmee_notify. Not called for a plain click (that opens `open_url`) or a
// dismissal. May be called on any thread; the strings are only valid during the call.
typedef void (*tmee_notify_action_cb)(void *ctx, const char *notification_id, const char *action_id);

// Sets up notifications (asks for authorization once) and registers the action callback
// (`cb` may be NULL). Returns 1 when notifications are available, 0 when the process is not
// running from an app bundle (UNUserNotificationCenter needs one); then nothing is set up.
int32_t tmee_notify_init(tmee_notify_action_cb cb, void *ctx);

// Posts a notification right away; a later one with the same `id` replaces it.
// `open_url` (nullable): opened when the user clicks the notification.
// `action_id`/`action_title` (nullable): one action button; choosing it calls the init callback.
// Returns 1 when posted, 0 when unavailable (not bundled) or `id` is NULL.
int32_t tmee_notify(const char *id, const char *title, const char *body, const char *open_url,
                    const char *action_id, const char *action_title);

// ---- Speech (SpeechAnalyzer + SpeechTranscriber, on-device) ----
// The blocking functions below wait on Swift concurrency: never call them on the main thread.

// JSON array of {"id":"en-US","name":"English (United States)","status":"installed"|"downloadable"}
// for SpeechTranscriber.supportedLocales (BCP 47 ids, English names, sorted by id).
// Free with tmee_string_free.
char *tmee_stt_locales(void);

// Receives install progress in [0, 1]. Never called concurrently, never after the install returns.
typedef void (*tmee_progress_cb)(void *ctx, double fraction);

// Installs the locale's speech assets via AssetInventory (no-op when installed; Apple downloads
// them). Blocking. `cb` may be NULL; it reports non-decreasing fractions ending with 1.0 on success,
// and starting with 0 before a download (only 1.0 when nothing was missing).
// An app can reserve only a few locales (AssetInventory.maximumReservedLocales): this, tmee_stt_start
// and tmee_stt_transcribe_file release one that none of them is using when there is no room left.
// TMEE_OK once installed; TMEE_ERR_UNSUPPORTED for a locale SpeechTranscriber does not support;
// TMEE_ERR_NOT_INSTALLED when the assets are still not installed afterwards; TMEE_ERR_OTHER when
// the download or install failed.
int32_t tmee_stt_install(const char *locale, tmee_progress_cb cb, void *ctx);

// Receives a transcription result. `text` is only valid during the call. Times are seconds from
// the start of the pushed audio (stream) or of the file.
// Stream failure: when the analyzer dies mid-stream, `cb` is called once more with `text` NULL
// (is_final false, times 0) and never again; later pushes are dropped and tmee_stt_finish returns
// TMEE_ERR_OTHER. tmee_stt_transcribe_file never passes NULL (it returns the error instead).
typedef void (*tmee_stt_cb)(void *ctx, bool is_final, const char *text, double start_s, double end_s);

// Starts a live stream: SpeechTranscriber(locale, reportingOptions [.volatileResults, .fastResults],
// attributeOptions [.audioTimeRange]). Pushed audio is float32 interleaved at `sample_rate` x
// `channels`, converted inside to the analyzer's best format and queued (at most 500 buffers; when
// the analyzer falls that far behind the oldest are dropped, which does not shift later times).
// `cb` runs on a non-main thread,
// never concurrently, never after tmee_stt_finish returns. Blocking. NULL on failure with `*err` set:
// TMEE_ERR_UNSUPPORTED (unknown locale), TMEE_ERR_NOT_INSTALLED (assets missing), TMEE_ERR_OTHER.
tmee_handle tmee_stt_start(const char *locale, uint32_t sample_rate, uint32_t channels,
                           tmee_stt_cb cb, void *ctx, int32_t *err);

// Copies `frames` frames into the stream. Never waits for recognition. No-op for an unknown or
// finished handle, or after the analyzer died.
void tmee_stt_push(tmee_handle h, const float *interleaved, uint32_t frames);

// Ends input (flushing the converter, then finalizeAndFinishThroughEndOfInput), delivers the
// remaining finals, waits at most 10 s, then releases `h`. TMEE_OK, or TMEE_ERR_OTHER on timeout,
// failure (including an analyzer that died earlier) or an unknown handle.
int32_t tmee_stt_finish(tmee_handle h);

// Transcribes a whole audio file (.caf, .m4a, .wav) with SpeechAnalyzer(inputAudioFile:),
// delivering finals only, in order. Blocking; `cb` is never called after it returns. Error codes
// as tmee_stt_start, or TMEE_ERR_OTHER when the file cannot be read.
int32_t tmee_stt_transcribe_file(const char *path, const char *locale, tmee_stt_cb cb, void *ctx);

// ---- Translation (Translation framework, on-device) ----
// The framework answers through the main queue: the blocking functions below need the main thread
// running its run loop, so never call them on the main thread (or inside Swift concurrency).
// They give up after a timeout: 15 s for queries (TMEE_ERR_OTHER), 30 s for a translation
// (TMEE_ERR_UNAVAILABLE).

// The user's first preferred language (Locale.preferredLanguages[0]) as language[-script]:
// "zh-Hans-CN" -> "zh-Hans", "en-US" -> "en". Free with tmee_string_free.
char *tmee_preferred_language(void);

// JSON array like tmee_stt_locales for LanguageAvailability().supportedLanguages, sorted by id,
// with "status" relative to the `source` language: "installed" | "downloadable" (supported, not
// downloaded) | "unsupported". Ids are language[-script][-region]: the script only for languages
// listed in several scripts ("zh-Hans", "zh-Hant"), the region only when it is not the default
// ("en", "en-GB", "zh-Hant-HK"). "[]" on failure. Free with tmee_string_free.
char *tmee_translation_languages(const char *source);

// A TranslationSession(installedSource:target:). NULL on failure with `*err` set:
// TMEE_ERR_NOT_INSTALLED when the pair is supported but not downloaded, TMEE_ERR_UNSUPPORTED when
// it cannot be translated (including source == target), TMEE_ERR_OTHER.
tmee_handle tmee_translator_new(const char *source, const char *target, int32_t *err);

// Translates `text`. Blocking; calls on one handle run one at a time. Returns the translation
// (free with tmee_string_free), or NULL with `*err` set (TMEE_ERR_NOT_INSTALLED,
// TMEE_ERR_UNSUPPORTED, TMEE_ERR_OTHER also for an unknown handle). TMEE_ERR_UNAVAILABLE: this or an
// earlier call timed out; the translator is dead and every later call fails at once.
char *tmee_translate(tmee_handle h, const char *text, int32_t *err);

// Releases a translator. No-op for NULL or an unknown handle.
void tmee_translator_free(tmee_handle h);

// ---- Playback (AVPlayer over an AVMutableComposition) ----
// AVPlayer readies the item, advances playback and completes seeks through the main queue, so the
// main thread must be running its run loop (an app's always is). tmee_player_open blocks until the
// item is ready: never call it on the main thread (or inside Swift concurrency). The other
// functions never wait and may be called from any thread, main included; they are no-ops (or
// return 0/false) for an unknown or closed handle.

// Opens `n` audio files (.caf, .m4a, ...) mixed into one timeline: file i's first audio track
// starts at max(offsets_ms[i], 0). Paused at 0, rate 1. NULL on failure (a missing or unreadable
// file, no audio track, n == 0, or not ready within 10 s) with `*err` set to TMEE_ERR_OTHER.
tmee_handle tmee_player_open(const char *const *paths, const int64_t *offsets_ms, uint32_t n, int32_t *err);
// As above. If video is non-NULL, also insert its first video track at max(video_offset_ms, 0).
tmee_handle tmee_player_open_media(const char *const *paths, const int64_t *offsets_ms, uint32_t n,
                                   const char *video, int64_t video_offset_ms, int32_t *err);
// Shows the video window on the main queue, titled `title` (UTF-8, copied before this returns;
// NULL: "Tmee"). Closing the window leaves playback alone.
void tmee_player_show_video(tmee_handle h, const char *title);
// The picture of the video at the playback position, for a caller that draws it itself: a retained
// CVPixelBufferRef (two planes, 4:2:0, full range, Metal compatible) to give back with
// tmee_frame_release. NULL without video, before its first picture, where the video has none, and
// when the picture for this position was returned before (nothing new to draw).
void *tmee_player_copy_frame(tmee_handle h);
// Width and height in pixels and the CoreVideo pixel format of such a picture.
void tmee_frame_info(void *frame, uint32_t *width, uint32_t *height, uint32_t *format);
void tmee_frame_release(void *frame);

// Plays at the current rate; from 0 when at the end.
void tmee_player_play(tmee_handle h);
void tmee_player_pause(tmee_handle h);

// Seeks exactly (zero tolerance) to `ms`, clamped to [0, duration]. tmee_player_position_ms
// reports the target at once, even before the seek completes.
void tmee_player_seek(tmee_handle h, int64_t ms);

// Current position in ms, in [0, duration].
int64_t tmee_player_position_ms(tmee_handle h);

// Length of the mixed timeline in ms (the latest track end).
int64_t tmee_player_duration_ms(tmee_handle h);

// True while playing; false when paused or stopped at the end.
bool tmee_player_is_playing(tmee_handle h);

// Playback rate (1 = normal; non-positive or non-finite values are ignored). Takes effect now if
// playing, else on the next play. Pitch is preserved.
void tmee_player_set_rate(tmee_handle h, float rate);

// Stops playback and releases the handle. No-op for NULL or an unknown handle.
void tmee_player_close(tmee_handle h);

#endif
