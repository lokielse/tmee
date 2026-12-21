//! Crash-safe CAF (Core Audio Format) writer and reader for 16-bit LPCM.
//!
//! The `data` chunk size is written as `-1` (unknown) while recording, which
//! CAF defines as "extends to end of file". A file that was never finished
//! (crash, power loss) is therefore still valid; `finish` patches the real size.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const DESC_CHUNK_SIZE: i64 = 32;
/// Offset of the `data` chunk size field: file header (8) + desc chunk (12 + 32) + `data` type (4).
const DATA_SIZE_OFFSET: u64 = 8 + 12 + 32 + 4;
/// Bytes at the start of the data chunk payload (edit count).
const EDIT_COUNT_LEN: i64 = 4;
const FLAG_LITTLE_ENDIAN: u32 = 2;

pub struct CafWriter {
    out: BufWriter<File>,
    channels: u16,
    frames: u64,
}

impl CafWriter {
    pub fn create(path: &Path, sample_rate: u32, channels: u16) -> io::Result<CafWriter> {
        if channels == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "channels must be > 0"));
        }
        let mut out = BufWriter::new(File::create(path)?);
        out.write_all(b"caff")?;
        out.write_all(&1u16.to_be_bytes())?; // version
        out.write_all(&0u16.to_be_bytes())?; // flags
        out.write_all(b"desc")?;
        out.write_all(&DESC_CHUNK_SIZE.to_be_bytes())?;
        out.write_all(&(sample_rate as f64).to_be_bytes())?;
        out.write_all(b"lpcm")?;
        // CAF integer PCM is signed; bit 1 set means little-endian.
        out.write_all(&FLAG_LITTLE_ENDIAN.to_be_bytes())?;
        out.write_all(&(2 * channels as u32).to_be_bytes())?; // bytes per packet
        out.write_all(&1u32.to_be_bytes())?; // frames per packet
        out.write_all(&(channels as u32).to_be_bytes())?;
        out.write_all(&16u32.to_be_bytes())?; // bits per channel
        out.write_all(b"data")?;
        out.write_all(&(-1i64).to_be_bytes())?; // unknown size
        out.write_all(&0u32.to_be_bytes())?; // edit count
        // Make the header durable immediately so even an instant crash leaves a valid file.
        out.flush()?;
        Ok(CafWriter { out, channels, frames: 0 })
    }

    /// Clamp to [-1, 1] and append as little-endian Int16. A trailing partial frame
    /// (`len % channels != 0`) is dropped so channels never shift. Returns frames written.
    pub fn write_f32(&mut self, interleaved: &[f32]) -> io::Result<u64> {
        let whole = interleaved.len() / self.channels as usize * self.channels as usize;
        let interleaved = &interleaved[..whole];
        let mut buf = Vec::with_capacity(interleaved.len() * 2);
        for &s in interleaved {
            let v = (s.clamp(-1.0, 1.0) * 32768.0).clamp(-32768.0, 32767.0) as i16;
            buf.extend_from_slice(&v.to_le_bytes());
        }
        self.out.write_all(&buf)?;
        let n = (interleaved.len() / self.channels as usize) as u64;
        self.frames += n;
        Ok(n)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    /// Flush and fsync file data (power-loss durability).
    pub fn sync(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.out.get_ref().sync_data()
    }

    /// Flush and patch the real data chunk size. Returns the number of frames written.
    pub fn finish(mut self) -> io::Result<u64> {
        self.out.flush()?;
        let size = EDIT_COUNT_LEN + (self.frames * self.channels as u64 * 2) as i64;
        let file = self.out.get_mut();
        file.seek(SeekFrom::Start(DATA_SIZE_OFFSET))?;
        file.write_all(&size.to_be_bytes())?;
        file.sync_all()?;
        Ok(self.frames)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CafAudio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Format and length of a CAF file, read from its header and size without loading the samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CafInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// Whole frames in the data chunk (a trailing partial frame is not counted).
    pub frames: u64,
}

impl CafInfo {
    /// `frames / sample_rate` in milliseconds (rounded down).
    pub fn duration_ms(&self) -> u64 {
        if self.sample_rate == 0 {
            return 0;
        }
        self.frames * 1000 / self.sample_rate as u64
    }
}

/// Parses chunks up to the start of the audio bytes (after the edit count). Returns the format and
/// the declared audio byte count (`None` for a `-1` "to end of file" data chunk).
fn read_header<R: Read>(f: &mut R) -> io::Result<(u32, u16, Option<u64>)> {
    let mut head = [0u8; 8];
    f.read_exact(&mut head)?;
    if &head[..4] != b"caff" {
        return Err(bad("not a CAF file"));
    }
    let mut fmt: Option<(u32, u16)> = None;
    loop {
        let mut ch = [0u8; 12];
        match f.read_exact(&mut ch) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(bad("missing data chunk")),
            Err(e) => return Err(e),
        }
        let size = i64::from_be_bytes(ch[4..12].try_into().unwrap());
        match &ch[..4] {
            b"desc" => {
                if size != DESC_CHUNK_SIZE {
                    return Err(bad("bad desc chunk size"));
                }
                let mut d = vec![0u8; size as usize];
                f.read_exact(&mut d)?;
                if &d[8..12] != b"lpcm" || u32::from_be_bytes(d[28..32].try_into().unwrap()) != 16 {
                    return Err(bad("unsupported format"));
                }
                let rate = f64::from_be_bytes(d[..8].try_into().unwrap()) as u32;
                let channels = u32::from_be_bytes(d[24..28].try_into().unwrap()) as u16;
                if channels == 0 {
                    return Err(bad("zero channels"));
                }
                fmt = Some((rate, channels));
            }
            b"data" => {
                let (sample_rate, channels) = fmt.ok_or_else(|| bad("data before desc"))?;
                let mut edit = [0u8; 4];
                f.read_exact(&mut edit)?;
                let audio = (size >= 0).then(|| (size - EDIT_COUNT_LEN).max(0) as u64);
                return Ok((sample_rate, channels, audio));
            }
            _ => {
                if size < 0 {
                    return Err(bad("unknown chunk with unknown size"));
                }
                io::copy(&mut f.by_ref().take(size as u64), &mut io::sink())?;
            }
        }
    }
}

/// Reads the header of a CAF file written by `CafWriter` and derives the frame count from the
/// data size, or from the file size when the size is `-1` (a recording that was never finished).
pub fn read_caf_info(path: &Path) -> io::Result<CafInfo> {
    let mut f = io::BufReader::new(File::open(path)?);
    let (sample_rate, channels, declared) = read_header(&mut f)?;
    let start = f.stream_position()?;
    let available = f.get_ref().metadata()?.len().saturating_sub(start);
    let bytes = declared.map_or(available, |d| d.min(available));
    Ok(CafInfo { sample_rate, channels, frames: bytes / (channels as u64 * 2) })
}

/// Read a CAF file written by `CafWriter`. A data size of `-1` reads to EOF;
/// a trailing partial frame is dropped.
pub fn read_caf(path: &Path) -> io::Result<CafAudio> {
    let mut f = io::BufReader::new(File::open(path)?);
    let (sample_rate, channels, declared) = read_header(&mut f)?;
    let mut raw = Vec::new();
    match declared {
        None => f.read_to_end(&mut raw)?,
        Some(n) => f.take(n).read_to_end(&mut raw)?,
    };
    let frame_bytes = channels as usize * 2;
    raw.truncate(raw.len() / frame_bytes * frame_bytes);
    let samples = raw.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
    Ok(CafAudio { sample_rate, channels, samples })
}
