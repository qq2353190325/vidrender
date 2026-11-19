//! ffmpeg command assembly and subprocess management (小内核.MD §4/§5).
//!
//! ffmpeg writes encoding stats to stderr continuously. If we never drain it,
//! the ~64KB pipe buffer fills, ffmpeg blocks, stops reading stdin, our
//! write_frame blocks — a deadlock. `drain_stderr` runs on a dedicated thread
//! that reads stderr line by line, keeps the last 32 lines for diagnostics and
//! parses `frame=` / `time=` into progress events.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use crate::frames::{EncodeOptions, FrameSpec, InputFormat, ProgressEvent};
use crate::{EncodeError, Result};

/// Callback invoked for each parsed progress event. Kept as Arc so it can be
/// shared with the stderr thread.
pub type ProgressCallback = Arc<dyn Fn(ProgressEvent) + Send + Sync>;

/// Build the ffmpeg argument list for a piped frame stream.
/// The executable name is deliberately not included.
pub fn build_args(spec: &FrameSpec, opts: &EncodeOptions, output: &Path) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-y".into(),
    ];

    match spec.input_format {
        InputFormat::RawVideo => {
            args.extend([
                "-f".into(),
                "rawvideo".into(),
                "-pix_fmt".into(),
                spec.pix_fmt.as_str().into(),
                "-s".into(),
                format!("{}x{}", spec.width, spec.height),
                "-r".into(),
                spec.fps.to_string(),
                "-i".into(),
                "-".into(),
            ]);
        }
        InputFormat::Image2Pipe => {
            // Explicit codec (mirrors HyperFrames' streamingEncoder.ts:283):
            // image2pipe's autodetect cannot classify very small flat JPEGs
            // (e.g. a black frame) and ffmpeg exits before the first write.
            args.extend([
                "-f".into(),
                "image2pipe".into(),
                "-vcodec".into(),
                "png".into(),
                "-framerate".into(),
                spec.fps.to_string(),
                "-i".into(),
                "-".into(),
            ]);
        }
        InputFormat::Image2PipeJpeg => {
            args.extend([
                "-f".into(),
                "image2pipe".into(),
                "-vcodec".into(),
                "mjpeg".into(),
                "-framerate".into(),
                spec.fps.to_string(),
                "-i".into(),
                "-".into(),
            ]);
        }
    }

    append_audio_input(&mut args, opts);

    if let Some((w, h)) = opts.scale {
        args.extend(["-vf".into(), format!("scale={w}:{h}:flags=lanczos")]);
    }

    args.extend([
        "-c:v".into(),
        "libx264".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-crf".into(),
        opts.crf.to_string(),
    ]);
    append_audio_output(&mut args, opts);
    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output.to_string_lossy().into_owned(),
    ]);

    args
}

/// Build the ffmpeg argument list for a directory of `frame_%06d.png` files
/// (used by FramesDirEncoder for debugging / A-B comparison).
pub fn build_dir_args(spec: &FrameSpec, opts: &EncodeOptions, dir: &Path, output: &Path) -> Vec<String> {
    let pattern = dir.join("frame_%06d.png").to_string_lossy().into_owned();
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-y".into(),
        "-f".into(),
        "image2".into(),
        "-framerate".into(),
        spec.fps.to_string(),
        "-i".into(),
        pattern,
    ];

    append_audio_input(&mut args, opts);

    if let Some((w, h)) = opts.scale {
        args.extend(["-vf".into(), format!("scale={w}:{h}:flags=lanczos")]);
    }

    args.extend([
        "-c:v".into(),
        "libx264".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-crf".into(),
        opts.crf.to_string(),
    ]);
    append_audio_output(&mut args, opts);
    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output.to_string_lossy().into_owned(),
    ]);

    args
}

/// Append the audio input (M4): `-stream_loop -1 -i <path>` when looping.
fn append_audio_input(args: &mut Vec<String>, opts: &EncodeOptions) {
    if let Some(path) = &opts.audio {
        if opts.loop_audio {
            args.extend(["-stream_loop".into(), "-1".into()]);
        }
        args.extend(["-i".into(), path.to_string_lossy().into_owned()]);
    }
}

/// Append audio codec flags when an audio input was added.
///
/// `-shortest` is only for the looping case: with `-stream_loop -1` the audio
/// never ends, so `-shortest` cuts at the video's end. Without looping, adding
/// `-shortest` makes ffmpeg quit as soon as the (shorter) audio ends, closing
/// the video stdin mid-write — so we omit it and let ffmpeg pad silence for the
/// remainder (音稿放完就静音).
fn append_audio_output(args: &mut Vec<String>, opts: &EncodeOptions) {
    if opts.audio.is_some() {
        args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
        if opts.loop_audio {
            args.push("-shortest".into());
        }
    }
}

/// Spawn ffmpeg with a piped stdin and piped stderr. stdout is discarded.
pub fn spawn(args: &[String]) -> Result<Child> {
    Command::new("ffmpeg")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            EncodeError::Spawn(format!(
                "ffmpeg could not be started ({e}); is it installed and on PATH?"
            ))
        })
}

/// Drain ffmpeg's stderr on a dedicated thread. Returns a join handle yielding
/// the last (up to) 32 lines, used to enrich a non-zero exit error.
pub fn drain_stderr(
    stderr: std::process::ChildStderr,
    on_progress: Option<ProgressCallback>,
) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let mut tail: VecDeque<String> = VecDeque::with_capacity(32);
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if let Some(ev) = parse_progress(&line) {
                if let Some(cb) = &on_progress {
                    cb(ev);
                }
            }
            if tail.len() == 32 {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        tail.into_iter().collect()
    })
}

/// Parse an ffmpeg status line like
/// `frame=   90 fps=0.0 q=-0.0 Lsize=... time=00:00:03.00 ...`
fn parse_progress(line: &str) -> Option<ProgressEvent> {
    let frame = find_field(line, "frame=").and_then(|s| s.parse::<u64>().ok())?;
    let time = find_field(line, "time=").and_then(parse_timestamp).unwrap_or(0.0);
    Some(ProgressEvent::Progress { frame, time })
}

/// Extract the value following `key` from a status line. ffmpeg pads values
/// with spaces (`frame=   90`), so skip whitespace after the key.
fn find_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(key)?;
    let rest = &line[at + key.len()..];
    let rest = rest.trim_start();
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let value = &rest[..end];
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// ffmpeg timestamps look like `00:00:03.00`.
fn parse_timestamp(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 3 {
        return s.parse::<f64>().ok();
    }
    let h: f64 = parts[0].parse().ok()?;
    let m: f64 = parts[1].parse().ok()?;
    let sec: f64 = parts[2].parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn spec(input_format: InputFormat) -> FrameSpec {
        FrameSpec {
            width: 1920,
            height: 1080,
            fps: 30.0,
            pix_fmt: crate::PixFmt::Bgra,
            input_format,
        }
    }

    #[test]
    fn rawvideo_args() {
        let args = build_args(&spec(InputFormat::RawVideo), &EncodeOptions::default(), Path::new("out.mp4"));
        assert_eq!(args[0], "-hide_banner");
        assert_eq!(args[4], "rawvideo");
        assert!(args.iter().any(|a| a == "-pix_fmt"));
        assert!(args.iter().any(|a| a == "bgra"));
        assert!(args.iter().any(|a| a == "1920x1080"));
        assert!(args.last().map(String::as_str) == Some("out.mp4"));
    }

    #[test]
    fn image2pipe_args() {
        let args = build_args(&spec(InputFormat::Image2Pipe), &EncodeOptions::default(), Path::new("out.mp4"));
        assert!(args.iter().any(|a| a == "image2pipe"));
        assert!(args.iter().any(|a| a == "30"));
    }

    #[test]
    fn scale_is_added_when_set() {
        let opts = EncodeOptions { crf: 20, scale: Some((1280, 720)), ..Default::default() };
        let args = build_args(&spec(InputFormat::RawVideo), &opts, Path::new("out.mp4"));
        assert!(args.iter().any(|a| a == "scale=1280:720:flags=lanczos"));
        assert!(args.iter().any(|a| a == "20"));
    }

    #[test]
    fn audio_input_is_added_with_loop_and_codec() {
        let opts = EncodeOptions {
            audio: Some(PathBuf::from("bgm.wav")),
            loop_audio: true,
            ..Default::default()
        };
        let args = build_args(&spec(InputFormat::RawVideo), &opts, Path::new("out.mp4"));
        let joined = args.join(" ");
        assert!(joined.contains("-stream_loop -1 -i bgm.wav"), "{joined}");
        assert!(joined.contains("-c:a aac -b:a 192k -shortest"), "{joined}");
    }

    #[test]
    fn audio_without_loop_omits_stream_loop_and_shortest() {
        let opts = EncodeOptions {
            audio: Some(PathBuf::from("bgm.wav")),
            loop_audio: false,
            ..Default::default()
        };
        let args = build_args(&spec(InputFormat::Image2Pipe), &opts, Path::new("out.mp4"));
        let joined = args.join(" ");
        assert!(!joined.contains("stream_loop"), "{joined}");
        assert!(!joined.contains("shortest"), "{joined}");
        assert!(joined.contains("-i bgm.wav"), "{joined}");
        assert!(joined.contains("-c:a aac"), "{joined}");
    }

    #[test]
    fn no_audio_has_no_audio_flags() {
        let args = build_args(&spec(InputFormat::RawVideo), &EncodeOptions::default(), Path::new("out.mp4"));
        let joined = args.join(" ");
        assert!(!joined.contains("c:a"), "{joined}");
        assert!(!joined.contains("shortest"), "{joined}");
    }

    #[test]
    fn parses_progress_line() {
        let ev = parse_progress("frame=   90 fps=0.0 q=-0.0 Lsize=N/A time=00:00:03.00 bitrate=N/A");
        match ev {
            Some(ProgressEvent::Progress { frame, time }) => {
                assert_eq!(frame, 90);
                assert!((time - 3.0).abs() < 1e-9);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn ignores_non_status_lines() {
        assert!(parse_progress("Input #0, rawvideo, from 'pipe:'").is_none());
    }
}
