//! Integration test: generate 90 raw BGRA frames, feed PipeEncoder, verify with ffprobe.
//! Requires ffmpeg/ffprobe on PATH.

use std::path::PathBuf;
use std::process::Command;

use vidrender_core::{EncodeOptions, Encoder, FrameSpec, InputFormat, PipeEncoder, PixFmt};

const W: u32 = 128;
const H: u32 = 72;
const FPS: u32 = 30;
const FRAMES: u32 = 90;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vidrender-core-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A solid-color BGRA frame that changes over time (so ffprobe sees a real video).
fn frame(index: u32) -> Vec<u8> {
    let r = ((index * 3) % 256) as u8;
    let g = ((index * 7) % 256) as u8;
    let b = ((index * 11) % 256) as u8;
    let mut buf = Vec::with_capacity((W * H * 4) as usize);
    for _ in 0..(W * H) {
        buf.extend_from_slice(&[b, g, r, 255]);
    }
    buf
}

#[test]
fn pipe_encoder_produces_valid_mp4() {
    let dir = temp_dir("pipe");
    let out = dir.join("out.mp4");

    let spec = FrameSpec {
        width: W,
        height: H,
        fps: FPS as f64,
        pix_fmt: PixFmt::Bgra,
        input_format: InputFormat::RawVideo,
    };
    let mut encoder = PipeEncoder::new(EncodeOptions::default(), None);
    encoder.start(&spec, &out).unwrap();
    for i in 0..FRAMES {
        encoder.write_frame(&frame(i)).unwrap();
    }
    let report = encoder.finish().unwrap();

    assert_eq!(report.frames_written, FRAMES as u64);
    assert!((report.duration_secs - 3.0).abs() < 1e-9);
    assert!(out.exists() && std::fs::metadata(&out).unwrap().len() > 0);

    // ffprobe: h264 / WxH / FRAMES frames.
    let probe = Command::new("ffprobe")
        .args([
            "-v", "error",
            "-select_streams", "v:0",
            "-show_entries", "stream=codec_name,width,height,nb_frames",
            "-of", "csv=p=0",
        ])
        .arg(&out)
        .output()
        .expect("ffprobe not on PATH");
    assert!(probe.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&probe.stderr));
    let csv = String::from_utf8_lossy(&probe.stdout);
    assert!(csv.contains("h264"), "unexpected codec: {csv}");
    assert!(csv.contains(&format!("{W},{H}")), "unexpected size: {csv}");
    assert!(csv.contains(&FRAMES.to_string()), "unexpected frame count: {csv}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn write_frame_rejects_wrong_size() {
    let dir = temp_dir("bad-size");
    let out = dir.join("out.mp4");
    let spec = FrameSpec {
        width: W,
        height: H,
        fps: FPS as f64,
        pix_fmt: PixFmt::Bgra,
        input_format: InputFormat::RawVideo,
    };
    let mut encoder = PipeEncoder::new(EncodeOptions::default(), None);
    encoder.start(&spec, &out).unwrap();
    assert!(encoder.write_frame(&[0u8; 16]).is_err());
    let _ = encoder.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
