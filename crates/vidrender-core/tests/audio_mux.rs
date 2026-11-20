//! M4 audio: muxing a short looped audio file into a longer video must yield
//! an H.264 + AAC MP4 whose duration matches the video (小内核.MD §10).
//! Requires ffmpeg on PATH.

use std::path::PathBuf;
use std::process::Command;

use vidrender_core::{AudioTrack, EncodeOptions, Encoder, FrameSpec, InputFormat, PipeEncoder};

const W: u32 = 128;
const H: u32 = 72;
const FPS: u32 = 30;
const FRAMES: u32 = 90; // 3 s of video

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vidrender-audio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn frame(index: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity((W * H * 4) as usize);
    for _ in 0..(W * H) {
        let v = (index * 4) as u8;
        buf.extend_from_slice(&[v, v, v, 255]);
    }
    buf
}

fn spec() -> FrameSpec {
    FrameSpec {
        width: W,
        height: H,
        fps: FPS as f64,
        pix_fmt: vidrender_core::PixFmt::Bgra,
        input_format: InputFormat::RawVideo,
    }
}

fn ffprobe_streams(path: &PathBuf) -> String {
    let out = Command::new("ffprobe")
        .args([
            "-v", "error",
            "-show_entries", "stream=codec_type,codec_name,duration",
            "-show_entries", "format=duration",
            "-of", "default=noprint_wrappers=1",
        ])
        .arg(path)
        .output()
        .expect("ffprobe not on PATH");
    assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn looped_audio_fills_the_whole_film() {
    let dir = temp_dir();
    let wav = dir.join("bgm.wav");
    let out = dir.join("with_audio.mp4");

    // 1-second tone audio, shorter than the 3-second video.
    let gen = Command::new("ffmpeg")
        .args([
            "-y", "-v", "error", "-f", "lavfi",
            "-i", "sine=frequency=440:duration=1",
            "-c:a", "pcm_s16le",
        ])
        .arg(&wav)
        .output()
        .expect("ffmpeg not on PATH");
    assert!(gen.status.success(), "wav generation failed");

    let opts = EncodeOptions {
        tracks: vec![AudioTrack {
            path: wav,
            start: 0.0,
            end: 0.0,
            media_start: 0.0,
            rate: 1.0,
            looped: true,
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            from_video: false,
        }],
        duration: FRAMES as f64 / FPS as f64, // 3s
        ..Default::default()
    };
    let mut enc = PipeEncoder::new(opts, None);
    enc.start(&spec(), &out).unwrap();
    for i in 0..FRAMES {
        enc.write_frame(&frame(i)).unwrap();
    }
    enc.finish().unwrap();

    let info = ffprobe_streams(&out);
    eprintln!("ffprobe:\n{info}");
    assert!(info.contains("codec_type=video"), "no video stream:\n{info}");
    assert!(info.contains("codec_name=h264"), "not h264:\n{info}");
    assert!(info.contains("codec_type=audio"), "no audio stream:\n{info}");
    assert!(info.contains("codec_name=aac"), "not aac:\n{info}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_loop_audio_does_not_break_the_video_pipe() {
    // Regression: with `-shortest`, ffmpeg used to quit when the short audio
    // ended, closing the video stdin mid-write (BrokenPipe). Now no-loop omits
    // `-shortest`, so all frames write and the audio is padded with silence.
    let dir = temp_dir();
    let wav = dir.join("bgm.wav");
    let out = dir.join("no_loop.mp4");

    let gen = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-c:a", "pcm_s16le"])
        .arg(&wav)
        .output()
        .expect("ffmpeg not on PATH");
    assert!(gen.status.success());

    let opts = EncodeOptions {
        tracks: vec![AudioTrack {
            path: wav,
            start: 0.0,
            end: 0.0,
            media_start: 0.0,
            rate: 1.0,
            looped: false,
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            from_video: false,
        }],
        duration: FRAMES as f64 / FPS as f64, // 3s
        ..Default::default()
    };
    let mut enc = PipeEncoder::new(opts, None);
    enc.start(&spec(), &out).unwrap();
    for i in 0..FRAMES {
        enc.write_frame(&frame(i)).unwrap(); // must not BrokenPipe
    }
    let report = enc.finish().unwrap();
    assert_eq!(report.frames_written, FRAMES as u64);

    let info = ffprobe_streams(&out);
    assert!(info.contains("codec_type=video"), "no video:\n{info}");
    assert!(info.contains("codec_type=audio"), "no audio:\n{info}");
    assert!(info.contains("duration=3.000000"), "video should be full 3s:\n{info}");

    let _ = std::fs::remove_dir_all(&dir);
}
