pub mod devices;
pub mod disk;
pub mod encode;
pub mod ffi;
pub mod mic;
pub mod mic_usage;
pub mod notify;
pub mod player;
pub mod speech;
pub mod system_audio;
pub mod translate;
pub mod video;

pub use devices::{InputDevice, list_input_devices};
pub use disk::volume_available_bytes;
pub use encode::{aac_bitrate, encode_aac};
pub use mic::MicCapture;
pub use mic_usage::processes_using_mic;
pub use system_audio::SystemAudioCapture;
pub use video::{CaptureTarget, ScreenRecorder, list_capture_targets, media_duration_ms};

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use tmee_model::{AudioFrame, FrameBus, TrackKind};

use crate::source::CaptureError;

/// ABI version of the linked TmeeKit Swift library.
pub fn kit_abi_version() -> u32 {
    // SAFETY: pure function with no arguments or side effects.
    unsafe { ffi::tmee_kit_abi_version() }
}

/// What the TmeeKit callback needs to publish frames; boxed and passed as the `ctx` pointer.
struct CallbackCtx {
    bus: FrameBus,
    kind: TrackKind,
    sample_rate: u32,
    channels: u16,
}

/// `tmee_audio_cb`: copies the interleaved samples into an `AudioFrame` and publishes it.
/// TmeeKit calls it from a non-realtime thread, so taking the bus lock and allocating is fine.
unsafe extern "C" fn audio_cb(ctx: *mut c_void, host_time_ns: u64, interleaved: *const f32, frames: u32, channels: u32, sample_rate: u32) {
    if ctx.is_null() || interleaved.is_null() || frames == 0 {
        return;
    }
    // SAFETY: `ctx` is the `CallbackCtx` owned by a `KitCapture`, which frees it only after
    // `tmee_capture_stop` returned (after which TmeeKit never calls back).
    let ctx = unsafe { &*(ctx as *const CallbackCtx) };
    if sample_rate != ctx.sample_rate || channels != ctx.channels as u32 {
        return; // never expected: TmeeKit converts to the fixed format. Dropping keeps the track file valid.
    }
    // SAFETY: TmeeKit guarantees `frames * channels` valid samples for the duration of the call.
    let samples = unsafe { std::slice::from_raw_parts(interleaved, frames as usize * channels as usize) };
    // A panic must not unwind into Swift.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        ctx.bus.publish(AudioFrame {
            track: ctx.kind,
            host_time_ns,
            sample_rate,
            channels: channels as u16,
            samples: samples.into(),
        });
    }));
}

/// A running TmeeKit capture: the handle plus the callback context it points into.
struct KitCapture {
    handle: ffi::TmeeHandle,
    ctx: *mut CallbackCtx,
}

// SAFETY: the handle is an opaque id usable from any thread; `ctx` is only freed in `stop`
// after TmeeKit has stopped calling back, and is otherwise only read by the callback.
unsafe impl Send for KitCapture {}

impl KitCapture {
    /// Boxes the context and calls `start(cb, ctx, &mut err)`, freeing the context on failure.
    fn start(
        bus: FrameBus,
        kind: TrackKind,
        (sample_rate, channels): (u32, u16),
        start: impl FnOnce(ffi::TmeeAudioCb, *mut c_void, *mut i32) -> ffi::TmeeHandle,
    ) -> Result<KitCapture, CaptureError> {
        let ctx = Box::into_raw(Box::new(CallbackCtx { bus, kind, sample_rate, channels }));
        let mut err = ffi::TMEE_OK;
        let handle = start(audio_cb, ctx as *mut c_void, &mut err);
        if handle.is_null() {
            // SAFETY: start failed, so TmeeKit holds no reference to `ctx`.
            drop(unsafe { Box::from_raw(ctx) });
            let what = format!("{} capture failed to start", kind.as_str());
            return Err(match err {
                ffi::TMEE_ERR_PERMISSION => CaptureError::PermissionDenied(what),
                ffi::TMEE_ERR_DEVICE_UNAVAILABLE => CaptureError::DeviceUnavailable(what),
                _ => CaptureError::Other(format!("{what} (code {err})")),
            });
        }
        Ok(KitCapture { handle, ctx })
    }

    fn stop(self) {
        // SAFETY: `handle` came from a successful start and is stopped exactly once here.
        unsafe { ffi::tmee_capture_stop(self.handle) };
        // SAFETY: `tmee_capture_stop` returned, so no callback is running or will run with `ctx`.
        drop(unsafe { Box::from_raw(self.ctx) });
    }
}
