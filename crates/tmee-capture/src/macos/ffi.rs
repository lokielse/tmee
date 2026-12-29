//! `extern "C"` declarations mirroring `macos/TmeeKit/Sources/TmeeKit/include/tmeekit.h`.
//! Keep both files in sync.

use std::ffi::{c_char, c_void};

pub const TMEE_OK: i32 = 0;
pub const TMEE_ERR_PERMISSION: i32 = 1;
pub const TMEE_ERR_DEVICE_UNAVAILABLE: i32 = 2;
pub const TMEE_ERR_OTHER: i32 = 3;
pub const TMEE_ERR_UNSUPPORTED: i32 = 4;
pub const TMEE_ERR_NOT_INSTALLED: i32 = 5;
pub const TMEE_ERR_UNAVAILABLE: i32 = 6;

pub const TMEE_TARGET_DISPLAY: u8 = 0;
pub const TMEE_TARGET_WINDOW: u8 = 1;

pub type TmeeAudioCb =
    unsafe extern "C" fn(ctx: *mut c_void, host_time_ns: u64, interleaved: *const f32, frames: u32, channels: u32, sample_rate: u32);

pub type TmeeHandle = *mut c_void;

pub type TmeeProgressCb = unsafe extern "C" fn(ctx: *mut c_void, fraction: f64);

pub type TmeeSttCb = unsafe extern "C" fn(ctx: *mut c_void, is_final: bool, text: *const c_char, start_s: f64, end_s: f64);

pub type TmeeNotifyActionCb = unsafe extern "C" fn(ctx: *mut c_void, notification_id: *const c_char, action_id: *const c_char);

unsafe extern "C" {
    pub fn tmee_kit_abi_version() -> u32;

    pub fn tmee_system_audio_start(cb: TmeeAudioCb, ctx: *mut c_void, err: *mut i32) -> TmeeHandle;
    pub fn tmee_mic_permission() -> i32;
    pub fn tmee_request_mic_permission(done: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void);
    pub fn tmee_mic_start(device_uid: *const c_char, voice_processing: bool, cb: TmeeAudioCb, ctx: *mut c_void, err: *mut i32) -> TmeeHandle;
    pub fn tmee_capture_stop(h: TmeeHandle);

    pub fn tmee_list_input_devices() -> *mut c_char;
    pub fn tmee_string_free(s: *mut c_char);
    pub fn tmee_processes_using_mic() -> *mut c_char;

    pub fn tmee_list_capture_targets() -> *mut c_char;
    pub fn tmee_video_start(kind: u8, id: u32, out_path: *const c_char, err: *mut i32) -> TmeeHandle;
    pub fn tmee_video_status(h: TmeeHandle) -> i32;
    pub fn tmee_video_set_paused(h: TmeeHandle, paused: bool);
    pub fn tmee_video_first_frame_host_ns(h: TmeeHandle) -> u64;
    pub fn tmee_media_duration_ms(path: *const c_char) -> i64;

    pub fn tmee_volume_available_bytes(path: *const c_char) -> i64;

    pub fn tmee_encode_aac(src_caf: *const c_char, dst_m4a: *const c_char, bitrate: u32) -> i32;

    pub fn tmee_notify_init(cb: Option<TmeeNotifyActionCb>, ctx: *mut c_void) -> i32;
    pub fn tmee_notify(
        id: *const c_char,
        title: *const c_char,
        body: *const c_char,
        open_url: *const c_char,
        action_id: *const c_char,
        action_title: *const c_char,
    ) -> i32;

    pub fn tmee_stt_locales() -> *mut c_char;
    pub fn tmee_stt_install(locale: *const c_char, cb: Option<TmeeProgressCb>, ctx: *mut c_void) -> i32;
    pub fn tmee_stt_start(locale: *const c_char, sample_rate: u32, channels: u32, cb: TmeeSttCb, ctx: *mut c_void, err: *mut i32) -> TmeeHandle;
    pub fn tmee_stt_push(h: TmeeHandle, interleaved: *const f32, frames: u32);
    pub fn tmee_stt_finish(h: TmeeHandle) -> i32;
    pub fn tmee_stt_transcribe_file(path: *const c_char, locale: *const c_char, cb: TmeeSttCb, ctx: *mut c_void) -> i32;

    pub fn tmee_preferred_language() -> *mut c_char;
    pub fn tmee_translation_languages(source: *const c_char) -> *mut c_char;
    pub fn tmee_translator_new(source: *const c_char, target: *const c_char, err: *mut i32) -> TmeeHandle;
    pub fn tmee_translate(h: TmeeHandle, text: *const c_char, err: *mut i32) -> *mut c_char;
    pub fn tmee_translator_free(h: TmeeHandle);

    pub fn tmee_player_open_media(paths: *const *const c_char, offsets_ms: *const i64, n: u32, video: *const c_char, video_offset_ms: i64, err: *mut i32) -> TmeeHandle;
    pub fn tmee_player_show_video(h: TmeeHandle, title: *const c_char);
    pub fn tmee_player_copy_frame(h: TmeeHandle) -> *mut c_void;
    pub fn tmee_frame_info(frame: *mut c_void, width: *mut u32, height: *mut u32, format: *mut u32);
    pub fn tmee_frame_release(frame: *mut c_void);
    pub fn tmee_player_play(h: TmeeHandle);
    pub fn tmee_player_pause(h: TmeeHandle);
    pub fn tmee_player_seek(h: TmeeHandle, ms: i64);
    pub fn tmee_player_position_ms(h: TmeeHandle) -> i64;
    pub fn tmee_player_duration_ms(h: TmeeHandle) -> i64;
    pub fn tmee_player_is_playing(h: TmeeHandle) -> bool;
    pub fn tmee_player_set_rate(h: TmeeHandle, rate: f32);
    pub fn tmee_player_close(h: TmeeHandle);
}
