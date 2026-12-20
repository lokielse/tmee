use std::fs::OpenOptions;

use tmee_capture::caf::{CafWriter, read_caf, read_caf_info};

fn sine(frames: usize, channels: usize) -> Vec<f32> {
    let mut v = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5;
        for _ in 0..channels {
            v.push(s);
        }
    }
    v
}

#[test]
fn roundtrip_finished_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.caf");
    let input = sine(48_000, 2);
    let mut w = CafWriter::create(&path, 48_000, 2).unwrap();
    w.write_f32(&input).unwrap();
    assert_eq!(w.finish().unwrap(), 48_000);

    let audio = read_caf(&path).unwrap();
    assert_eq!(audio.sample_rate, 48_000);
    assert_eq!(audio.channels, 2);
    assert_eq!(audio.samples.len(), 96_000);
    for (got, want) in audio.samples.iter().zip(input.iter()).take(100) {
        let want = (want * 32767.0).round() as i32;
        assert!((*got as i32 - want).abs() <= 1, "{got} vs {want}");
    }
}

fn write_unfinished(path: &std::path::Path) {
    let mut w = CafWriter::create(path, 48_000, 2).unwrap();
    w.write_f32(&sine(48_000, 2)).unwrap();
    w.flush().unwrap();
    std::mem::forget(w);
}

#[test]
fn truncated_file_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.caf");
    write_unfinished(&path);
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    let len = f.metadata().unwrap().len();
    f.set_len(len - 3).unwrap();

    let audio = read_caf(&path).unwrap();
    assert_eq!(audio.channels, 2);
    assert_eq!(audio.samples.len() / 2, 47_999);
}

#[cfg(target_os = "macos")]
#[test]
fn afinfo_accepts_unfinished_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u.caf");
    write_unfinished(&path);
    let out = std::process::Command::new("/usr/bin/afinfo").arg(&path).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn clamps_out_of_range() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.caf");
    let mut w = CafWriter::create(&path, 48_000, 2).unwrap();
    w.write_f32(&[2.0, -2.0]).unwrap();
    w.finish().unwrap();
    assert_eq!(read_caf(&path).unwrap().samples, vec![32767, -32768]);
}

#[test]
fn partial_frame_is_dropped_on_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.caf");
    let mut w = CafWriter::create(&path, 48_000, 2).unwrap();
    assert_eq!(w.write_f32(&[0.5, 0.5, 0.5]).unwrap(), 1);
    assert_eq!(w.write_f32(&[0.1, 0.2]).unwrap(), 1);
    assert_eq!(w.finish().unwrap(), 2);
    assert_eq!(read_caf(&path).unwrap().samples.len(), 4);
}

#[test]
fn corrupt_desc_size_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.caf");
    let mut b = b"caff\0\x01\0\0desc".to_vec();
    b.extend_from_slice(&i64::MAX.to_be_bytes());
    std::fs::write(&path, b).unwrap();
    assert!(read_caf(&path).is_err());
}

#[test]
fn info_of_finished_and_unfinished_files() {
    let dir = tempfile::tempdir().unwrap();
    let done = dir.path().join("done.caf");
    let mut w = CafWriter::create(&done, 48_000, 2).unwrap();
    w.write_f32(&sine(24_000, 2)).unwrap();
    w.finish().unwrap();
    let i = read_caf_info(&done).unwrap();
    assert_eq!((i.sample_rate, i.channels, i.frames, i.duration_ms()), (48_000, 2, 24_000, 500));

    // Crash: size never patched, plus half a frame of garbage at the end.
    let open = dir.path().join("open.caf");
    let mut w = CafWriter::create(&open, 48_000, 1).unwrap();
    w.write_f32(&sine(96_000, 1)).unwrap();
    w.flush().unwrap();
    std::mem::forget(w);
    std::io::Write::write_all(&mut OpenOptions::new().append(true).open(&open).unwrap(), &[1]).unwrap();
    let i = read_caf_info(&open).unwrap();
    assert_eq!((i.sample_rate, i.channels, i.frames, i.duration_ms()), (48_000, 1, 96_000, 2_000));
    assert_eq!(read_caf(&open).unwrap().samples.len() as u64, i.frames);

    assert!(read_caf_info(&dir.path().join("missing.caf")).is_err());
}
