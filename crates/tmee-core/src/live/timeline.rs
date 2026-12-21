//! Stream timeline: maps positions in a continuous stream of frames to media milliseconds.

/// Pushed frames are contiguous; an anchor `(stream_frame, media_ms)` is only recorded at the
/// start and where the media time jumps (a gap), so memory stays bounded over long meetings.
#[derive(Debug, Clone)]
pub struct StreamTimeline {
    sample_rate: u32,
    anchors: Vec<(u64, i64)>,
    frames: u64,
}

/// Tolerance before a push is treated as a discontinuity.
const ANCHOR_TOLERANCE_MS: f64 = 20.0;

impl StreamTimeline {
    pub fn new(sample_rate: u32) -> StreamTimeline {
        StreamTimeline { sample_rate, anchors: Vec::new(), frames: 0 }
    }

    fn ms_from(&self, anchor: (u64, i64), frame: u64) -> f64 {
        anchor.1 as f64 + (frame as f64 - anchor.0 as f64) * 1000.0 / self.sample_rate as f64
    }

    /// Appends `frames` frames whose first frame sits at `media_ms`.
    pub fn push(&mut self, frames: u64, media_ms: i64) {
        let continues = self.anchors.last().is_some_and(|&a| (self.ms_from(a, self.frames) - media_ms as f64).abs() <= ANCHOR_TOLERANCE_MS);
        if !continues {
            self.anchors.push((self.frames, media_ms));
        }
        self.frames += frames;
    }

    /// Media milliseconds of `stream_s` seconds into the stream (0 before any push).
    pub fn media_ms(&self, stream_s: f64) -> i64 {
        let frame = (stream_s * self.sample_rate as f64).round().max(0.0) as u64;
        let i = self.anchors.partition_point(|a| a.0 <= frame);
        match self.anchors.get(i.saturating_sub(1)) {
            Some(&a) => self.ms_from(a, frame).round() as i64,
            None => 0,
        }
    }

    pub fn anchors(&self) -> usize {
        self.anchors.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contiguous_pushes_keep_one_anchor() {
        let start = 1234;
        let mut t = StreamTimeline::new(48_000);
        for i in 0..360_000i64 {
            t.push(480, start + i * 10);
        }
        assert_eq!(t.anchors(), 1);
        assert_eq!(t.media_ms(3600.0), 3_600_000 + start);
    }

    #[test]
    fn gap_adds_anchor() {
        let mut t = StreamTimeline::new(48_000);
        t.push(48_000, 0);
        t.push(48_000, 5000);
        assert_eq!(t.anchors(), 2);
        assert_eq!(t.media_ms(0.5), 500);
        assert_eq!(t.media_ms(1.5), 5500);
    }

    #[test]
    fn small_jitter_is_absorbed() {
        let mut t = StreamTimeline::new(48_000);
        t.push(4800, 0);
        t.push(4800, 110); // 10 ms off
        assert_eq!(t.anchors(), 1);
    }
}
