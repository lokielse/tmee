//! Meeting playback through TmeeKit: the recorded tracks mixed on one timeline and played by
//! AVPlayer, which works through the main queue (the main thread must be running its run loop, as
//! the app's does). `open` blocks until the files are loaded and ready: never call it on the main
//! thread. Every other method returns at once and is safe on the main thread.

use std::ffi::{CString, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use super::ffi;

/// An open player over one or more audio files, paused at 0 after `open`.
#[derive(Debug)]
pub struct Player {
    handle: ffi::TmeeHandle,
    has_video: bool,
}

// SAFETY: the handle is an opaque id usable from any thread; TmeeKit guards the player behind it.
unsafe impl Send for Player {}

/// A picture of the screen recording as CoreVideo keeps it: a retained `CVPixelBufferRef` with two
/// planes (4:2:0, full range) that Metal can draw. Released when dropped.
#[derive(Debug)]
pub struct VideoFrame(NonNull<c_void>);

/// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` ('420f'): what `VideoFrame`s are.
pub const FRAME_FORMAT: u32 = u32::from_be_bytes(*b"420f");

// SAFETY: a CVPixelBuffer may be retained, released and read from any thread.
unsafe impl Send for VideoFrame {}

impl VideoFrame {
    fn info(&self) -> (u32, u32, u32) {
        let (mut width, mut height, mut format) = (0, 0, 0);
        // SAFETY: the buffer is retained by `self`, and the three out-pointers are valid.
        unsafe { ffi::tmee_frame_info(self.0.as_ptr(), &mut width, &mut height, &mut format) };
        (width, height, format)
    }

    /// Width and height in pixels.
    pub fn size(&self) -> (u32, u32) {
        let (width, height, _) = self.info();
        (width, height)
    }

    /// The CoreVideo pixel format: `FRAME_FORMAT`.
    pub fn pixel_format(&self) -> u32 {
        self.info().2
    }

    /// The retained `CVPixelBufferRef`. Whoever takes it releases it (`CFRelease`).
    pub fn into_raw(self) -> NonNull<c_void> {
        let buffer = self.0;
        std::mem::forget(self);
        buffer
    }
}

impl Drop for VideoFrame {
    fn drop(&mut self) {
        // SAFETY: the buffer was retained for `self` and is released exactly once.
        unsafe { ffi::tmee_frame_release(self.0.as_ptr()) }
    }
}

fn c_path(path: &Path) -> Result<CString, String> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| format!("invalid path {}", path.display()))
}

/// A window title for Swift. A C string ends at a NUL, so a title with one in it is cut there.
fn c_title(title: &str) -> CString {
    CString::new(title.split('\0').next().unwrap_or_default()).unwrap_or_default()
}

impl Player {
    /// Mixes `tracks` (file, offset in ms on the media timeline) into one timeline, each file
    /// starting at `max(offset, 0)`. Fails for no tracks, a missing or unreadable file, or when the
    /// main queue does not answer within 10 s.
    pub fn open(tracks: &[(PathBuf, i64)]) -> Result<Player, String> {
        Self::open_media(tracks, None)
    }

    /// Adds the first video track at its recorded offset. A damaged or missing screen
    /// recording must never prevent playback of the audio.
    pub fn open_with_video(tracks: &[(PathBuf, i64)], video: &Path, offset_ms: i64) -> Result<Player, String> {
        if video.is_file()
            && let Ok(player) = Self::open_media(tracks, Some((video, offset_ms)))
        {
            return Ok(player);
        }
        Self::open(tracks)
    }

    pub fn has_video(&self) -> bool {
        self.has_video
    }

    /// Shows or raises the companion window, called `title`, without changing playback.
    pub fn show_video(&self, title: &str) {
        let title = c_title(title);
        if self.has_video {
            // SAFETY: as in `play`; `title` is a NUL-terminated string that outlives the call,
            // and Swift copies it before it returns.
            unsafe { ffi::tmee_player_show_video(self.handle, title.as_ptr()) }
        }
    }

    /// The picture of the video at the playback position, for a view that draws it itself.
    /// `None` without video, before its first picture, where the video has none, and when the
    /// picture for this position was returned before: the caller keeps what it has.
    pub fn frame(&self) -> Option<VideoFrame> {
        // SAFETY: as in `play`; a non-null result is a retained buffer that `VideoFrame` owns.
        NonNull::new(unsafe { ffi::tmee_player_copy_frame(self.handle) }).map(VideoFrame)
    }

    fn open_media(tracks: &[(PathBuf, i64)], video: Option<(&Path, i64)>) -> Result<Player, String> {
        if tracks.is_empty() {
            return Err("no audio to play".to_owned());
        }
        if let Some((missing, _)) = tracks.iter().find(|(p, _)| !p.is_file()) {
            return Err(format!("{} not found", missing.display()));
        }
        let paths = tracks.iter().map(|(p, _)| c_path(p)).collect::<Result<Vec<_>, _>>()?;
        let ptrs: Vec<_> = paths.iter().map(|p| p.as_ptr()).collect();
        let offsets: Vec<i64> = tracks.iter().map(|&(_, o)| o).collect();
        let n = u32::try_from(tracks.len()).map_err(|_| "too many tracks".to_owned())?;
        let screen = video.map(|(p, _)| c_path(p)).transpose()?;
        let path = screen.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let offset = video.map_or(0, |(_, ms)| ms);
        let mut err = ffi::TMEE_OK;
        // SAFETY: `ptrs` and `offsets` hold `n` elements and, with the strings `ptrs` points
        // into, and the optional screen path, outlive the call; `err` is a valid out-pointer.
        let handle = unsafe { ffi::tmee_player_open_media(ptrs.as_ptr(), offsets.as_ptr(), n, path, offset, &mut err) };
        if handle.is_null() {
            let names: Vec<_> = tracks.iter().map(|(p, _)| p.display().to_string()).collect();
            return Err(format!("cannot open {} for playback (code {err})", names.join(", ")));
        }
        Ok(Player { handle, has_video: video.is_some() })
    }

    /// Plays at the current rate; from the start when at the end.
    pub fn play(&self) {
        // SAFETY: `handle` is live until drop.
        unsafe { ffi::tmee_player_play(self.handle) }
    }

    pub fn pause(&self) {
        // SAFETY: as in `play`.
        unsafe { ffi::tmee_player_pause(self.handle) }
    }

    /// Seeks exactly to `ms`, clamped to the timeline; `position_ms` reports it at once.
    pub fn seek(&self, ms: i64) {
        // SAFETY: as in `play`.
        unsafe { ffi::tmee_player_seek(self.handle, ms) }
    }

    pub fn position_ms(&self) -> i64 {
        // SAFETY: as in `play`.
        unsafe { ffi::tmee_player_position_ms(self.handle) }
    }

    /// Length of the timeline: the latest track end.
    pub fn duration_ms(&self) -> i64 {
        // SAFETY: as in `play`.
        unsafe { ffi::tmee_player_duration_ms(self.handle) }
    }

    /// False when paused or stopped at the end.
    pub fn is_playing(&self) -> bool {
        // SAFETY: as in `play`.
        unsafe { ffi::tmee_player_is_playing(self.handle) }
    }

    /// Playback rate (1 = normal, pitch preserved); applies now if playing, else on the next
    /// `play`. Non-positive or non-finite rates are ignored.
    pub fn set_rate(&self, rate: f32) {
        // SAFETY: as in `play`.
        unsafe { ffi::tmee_player_set_rate(self.handle, rate) }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: `handle` came from tmee_player_open_media and is closed exactly once.
        unsafe { ffi::tmee_player_close(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::c_title;

    #[test]
    fn a_window_title_goes_to_swift_as_it_is_up_to_a_nul() {
        assert_eq!(c_title("Atlas weekly — 屏幕录制").to_str(), Ok("Atlas weekly — 屏幕录制"));
        assert_eq!(c_title("Sync\0 — Screen recording").to_str(), Ok("Sync"));
        assert_eq!(c_title("").to_bytes(), b"");
    }
}
