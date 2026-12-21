//! Meeting playback through TmeeKit: the recorded tracks mixed on one timeline and played by
//! AVPlayer, which works through the main queue (the main thread must be running its run loop, as
//! the app's does). `open` blocks until the files are loaded and ready: never call it on the main
//! thread. Every other method returns at once and is safe on the main thread.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::ffi;

/// An open player over one or more audio files, paused at 0 after `open`.
#[derive(Debug)]
pub struct Player {
    handle: ffi::TmeeHandle,
}

// SAFETY: the handle is an opaque id usable from any thread; TmeeKit guards the player behind it.
unsafe impl Send for Player {}

fn c_path(path: &Path) -> Result<CString, String> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| format!("invalid path {}", path.display()))
}

impl Player {
    /// Mixes `tracks` (file, offset in ms on the media timeline) into one timeline, each file
    /// starting at `max(offset, 0)`. Fails for no tracks, a missing or unreadable file, or when the
    /// main queue does not answer within 10 s.
    pub fn open(tracks: &[(PathBuf, i64)]) -> Result<Player, String> {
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
        let mut err = ffi::TMEE_OK;
        // SAFETY: `ptrs` and `offsets` hold `n` elements and, with the strings `ptrs` points
        // into, outlive the call; `err` is a valid out-pointer.
        let handle = unsafe { ffi::tmee_player_open(ptrs.as_ptr(), offsets.as_ptr(), n, &mut err) };
        if handle.is_null() {
            let names: Vec<_> = tracks.iter().map(|(p, _)| p.display().to_string()).collect();
            return Err(format!("cannot open {} for playback (code {err})", names.join(", ")));
        }
        Ok(Player { handle })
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
        // SAFETY: `handle` came from tmee_player_open and is closed exactly once.
        unsafe { ffi::tmee_player_close(self.handle) };
    }
}
