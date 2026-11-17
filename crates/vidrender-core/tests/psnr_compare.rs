//! A/B test: the same PNG frames through PipeEncoder (image2pipe) and
//! FramesDirEncoder must produce visually identical video
//! (小内核.MD §9 / 大内核.MD §8: PSNR >= 40 dB). Requires ffmpeg on PATH.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use vidrender_core::{EncodeOptions, Encoder, FrameSpec, FramesDirEncoder, InputFormat, PipeEncoder};

const W: u32 = 128;
const H: u32 = 72;
const FPS: u32 = 30;
const FRAMES: u32 = 30;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vidrender-psnr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A deterministic BGRA frame that changes over time.
fn raw_frame(index: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            let r = (x as u8).wrapping_add((index * 5) as u8);
            let g = (y as u8).wrapping_add((index * 3) as u8);
            let b = ((x + y) as u8).wrapping_mul(2).wrapping_add(index as u8);
            buf.extend_from_slice(&[b, g, r, 255]);
        }
    }
    buf
}

/// Encode one raw BGRA frame to a PNG in memory via ffmpeg.
fn png_frame(index: u32) -> Vec<u8> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner", "-loglevel", "error",
            "-f", "rawvideo", "-pix_fmt", "bgra",
            "-s", &format!("{W}x{H}"), "-i", "-",
            "-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg not on PATH");
    child.stdin.take().unwrap().write_all(&raw_frame(index)).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "raw->png failed: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn spec() -> FrameSpec {
    FrameSpec {
        width: W,
        height: H,
        fps: FPS as f64,
        pix_fmt: vidrender_core::PixFmt::Bgra,
        input_format: InputFormat::Image2Pipe,
    }
}

fn encode_pipe(frames: &[Vec<u8>], out: &Path) {
    let mut enc = PipeEncoder::new(EncodeOptions::default(), None);
    enc.start(&spec(), out).unwrap();
    for png in frames {
        enc.write_frame(png).unwrap();
    }
    enc.finish().unwrap();
}

fn encode_dir(frames: &[Vec<u8>], dir: &Path, out: &Path) {
    let mut enc = FramesDirEncoder::new(dir, EncodeOptions::default(), None);
    enc.start(&spec(), out).unwrap();
    for png in frames {
        enc.write_frame(png).unwrap();
    }
    enc.finish().unwrap();
}

/// Average PSNR between two videos, parsed from ffmpeg's `psnr` filter.
fn psnr_db(a: &Path, b: &Path) -> f64 {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-i"])
        .arg(a)
        .args(["-i"])
        .arg(b)
        .args(["-lavfi", "psnr", "-f", "null", "-"])
        .output()
        .expect("ffmpeg not on PATH");
    let text = String::from_utf8_lossy(&output.stderr);
    // e.g. "PSNR y:48.13 u:49.02 v:48.77 average:48.42 min:... max:..."
    let marker = "average:";
    let rest = text
        .rsplit(marker)
        .next()
        .unwrap_or_else(|| panic!("no PSNR average in ffmpeg output:\n{text}"));
    let value: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == 'i' || *c == 'n' || *c == 'f')
        .collect();
    if value.starts_with("inf") {
        return f64::INFINITY;
    }
    value.parse::<f64>().unwrap_or_else(|_| panic!("bad PSNR value `{value}` in:\n{text}"))
}

#[test]
fn pipe_and_dir_are_within_40db() {
    let dir = temp_dir("ab");
    let pipe_mp4 = dir.join("pipe.mp4");
    let frames_dir = dir.join("frames");
    let dir_mp4 = dir.join("dir.mp4");

    let frames: Vec<Vec<u8>> = (0..FRAMES).map(png_frame).collect();
    encode_pipe(&frames, &pipe_mp4);
    encode_dir(&frames, &frames_dir, &dir_mp4);

    let db = psnr_db(&pipe_mp4, &dir_mp4);
    eprintln!("pipe vs dir PSNR: {db:.2} dB");
    assert!(db >= 40.0, "PSNR {db:.2} dB < 40 dB");

    let _ = std::fs::remove_dir_all(&dir);
}
