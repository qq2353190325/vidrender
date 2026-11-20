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

use crate::frames::{AudioTrack, EncodeOptions, FrameSpec, InputFormat, ProgressEvent};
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

    let audio_inputs_start = append_audio_inputs(&mut args, &opts.tracks, 1);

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
    append_audio_output(&mut args, &opts.tracks, opts.duration, audio_inputs_start, true);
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

    let audio_inputs_start = append_audio_inputs(&mut args, &opts.tracks, 1);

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
    append_audio_output(&mut args, &opts.tracks, opts.duration, audio_inputs_start, true);
    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output.to_string_lossy().into_owned(),
    ]);

    args
}

/// Append one audio input per track. `first_index` is the ffmpeg input index
/// of the first track: 1 when a video input occupies index 0, 0 for an
/// audio-only mix command.
fn append_audio_inputs(args: &mut Vec<String>, tracks: &[AudioTrack], first_index: usize) -> usize {
    for track in tracks {
        if track.looped {
            args.extend(["-stream_loop".into(), "-1".into()]);
        }
        // Audio files: input-side -ss/-t is exact and fast. Video files:
        // input-side -ss can snap to a keyframe (HY extractAudioSegment's
        // reason for filter-side trim), so leave the whole stream to the
        // filtergraph which trims by timestamp.
        if !track.from_video {
            if track.media_start > 0.0 {
                args.extend(["-ss".into(), format!("{:.6}", track.media_start)]);
            }
            let window = track_window(track);
            if window > 0.0 {
                args.extend(["-t".into(), format!("{:.6}", window)]);
            }
        }
        args.extend(["-i".into(), track.path.to_string_lossy().into_owned()]);
    }
    first_index
}

/// Window length of a track (end - start), or 0 when it means "film duration"
/// (resolved by the caller via `end`/`duration`).
fn track_window(track: &AudioTrack) -> f64 {
    if track.end > track.start { track.end - track.start } else { 0.0 }
}

/// Append the multi-track mix graph plus audio codec flags.
///
/// Each track: `adelay` to its timeline start, `atempo` for playback rate.
/// All tracks are mixed with `amix`, then padded/trimmed to the exact film
/// duration (mirrors HyperFrames' `apad,asetpts,atrim` delivery shape).
fn append_audio_output(
    args: &mut Vec<String>,
    tracks: &[AudioTrack],
    duration: f64,
    first_audio_idx: usize,
    include_video_map: bool,
) {
    if tracks.is_empty() {
        return;
    }
    let mut graph = String::new();
    let mut labels = Vec::new();
    for (i, track) in tracks.iter().enumerate() {
        let input = first_audio_idx + i;
        let out = format!("[a{i}]");
        let window = {
            let w = track_window(track);
            if w > 0.0 { w } else { duration }
        };
        let mut chain = format!("[{input}:a]");
        // Video-sourced audio: trim by timestamp, not input seek, so a
        // keyframe snap cannot shift the audio (HY extractAudioSegment).
        if track.from_video {
            let start = track.media_start;
            let end = start + window.max(0.0);
            chain.push_str(&format!(
                "atrim=start={start:.6}:end={end:.6},asetpts=PTS-STARTPTS,aresample=async=1:first_pts=0,"
            ));
        }
        let rate = track.rate.clamp(0.5, 2.0);
        chain.push_str(&format!("atempo={rate}"));
        // Linear gain (data-volume).
        if (track.volume - 1.0).abs() > f64::EPSILON {
            chain.push_str(&format!(",volume={:.6}", track.volume.max(0.0)));
        }
        // Clip-edge fades (data-fade-in / data-fade-out), clamped to window.
        let fade_in = track.fade_in.max(0.0).min(window);
        if fade_in > 0.0 {
            chain.push_str(&format!(",afade=t=in:st=0:d={fade_in:.6}"));
        }
        let fade_out = track.fade_out.max(0.0).min(window);
        if fade_out > 0.0 {
            chain.push_str(&format!(
                ",afade=t=out:st={:.6}:d={fade_out:.6}",
                (window - fade_out).max(0.0)
            ));
        }
        // Timeline placement after all sample-domain effects.
        let delay_ms = (track.start * 1000.0).round() as i64;
        if delay_ms > 0 {
            chain.push_str(&format!(",adelay={delay_ms}|{delay_ms}"));
        }
        chain.push_str(&format!("{out};"));
        graph.push_str(&chain);
        labels.push(out);
    }
    graph.push_str(&format!(
        "{}amix=inputs={}:dropout_transition=0[mixed];",
        labels.join(""),
        tracks.len()
    ));
    if duration > 0.0 {
        graph.push_str(&format!(
            "[mixed]apad,asetpts=N/SR/TB,atrim=0:{duration:.6}[out]"
        ));
    } else {
        graph.push_str("[mixed]apad,asetpts=N/SR/TB[out]");
    }
    args.extend(["-filter_complex".into(), graph]);
    if include_video_map {
        args.extend(["-map".into(), "0:v".into()]);
    }
    args.extend(["-map".into(), "[out]".into()]);
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
}

/// Build an audio-only mix command: produces a standalone AAC file from the
/// tracks, used by the parallel path to mux audio once after video concat.
pub fn build_audio_mix_args(tracks: &[AudioTrack], duration: f64, output: &Path) -> Vec<String> {
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-y".into()];
    let first = append_audio_inputs(&mut args, tracks, 0);
    append_audio_output(&mut args, tracks, duration, first, false);
    args.push(output.to_string_lossy().into_owned());
    args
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

    fn track(path: &str, start: f64, end: f64, looped: bool) -> AudioTrack {
        AudioTrack {
            path: PathBuf::from(path),
            start,
            end,
            media_start: 0.0,
            rate: 1.0,
            looped,
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            from_video: false,
        }
    }

    #[test]
    fn single_track_with_loop_and_codec() {
        let opts = EncodeOptions {
            tracks: vec![track("bgm.wav", 0.0, 45.0, true)],
            duration: 45.0,
            ..Default::default()
        };
        let args = build_args(&spec(InputFormat::RawVideo), &opts, Path::new("out.mp4"));
        let joined = args.join(" ");
        assert!(joined.contains("-stream_loop -1"), "{joined}");
        assert!(joined.contains("-i bgm.wav"), "{joined}");
        assert!(joined.contains("-filter_complex"), "{joined}");
        assert!(joined.contains("amix=inputs=1"), "{joined}");
        assert!(joined.contains("atrim=0:45.000000"), "{joined}");
        assert!(joined.contains("-c:a aac -b:a 192k"), "{joined}");
        assert!(!joined.contains("-shortest"), "{joined}");
    }

    #[test]
    fn two_tracks_mixed_with_timing() {
        let mut t1 = track("a.wav", 2.0, 5.0, false);
        t1.media_start = 1.0;
        t1.rate = 1.5;
        let opts = EncodeOptions {
            tracks: vec![t1, track("b.wav", 0.0, 3.0, false)],
            duration: 10.0,
            ..Default::default()
        };
        let args = build_args(&spec(InputFormat::Image2Pipe), &opts, Path::new("out.mp4"));
        let joined = args.join(" ");
        assert!(joined.contains("-ss 1.000000 -t 3.000000 -i a.wav"), "{joined}");
        assert!(joined.contains("atempo=1.5"), "{joined}");
        assert!(joined.contains("adelay=2000|2000"), "{joined}");
        assert!(joined.contains("[a0][a1]amix=inputs=2"), "{joined}");
        assert!(joined.contains("atrim=0:10.000000"), "{joined}");
    }

    #[test]
    fn volume_and_fades_in_filtergraph() {
        let mut t = track("a.wav", 0.0, 4.0, false);
        t.volume = 0.5;
        t.fade_in = 0.5;
        t.fade_out = 1.0;
        let args = build_audio_mix_args(&[t], 4.0, Path::new("a.m4a"));
        let joined = args.join(" ");
        assert!(joined.contains("volume=0.500000"), "{joined}");
        assert!(joined.contains("afade=t=in:st=0:d=0.500000"), "{joined}");
        assert!(joined.contains("afade=t=out:st=3.000000:d=1.000000"), "{joined}");
    }

    #[test]
    fn video_track_uses_filter_side_trim() {
        let mut t = track("clip.mp4", 2.0, 5.0, false);
        t.from_video = true;
        t.media_start = 1.0;
        let args = build_audio_mix_args(&[t], 10.0, Path::new("a.m4a"));
        let joined = args.join(" ");
        assert!(joined.contains("atrim=start=1.000000:end=4.000000"), "{joined}");
        assert!(joined.contains("asetpts=PTS-STARTPTS,aresample=async=1:first_pts=0"), "{joined}");
        // Video tracks must NOT use input-side seek.
        assert!(!joined.contains("-ss 1.000000"), "{joined}");
    }

    #[test]
    fn audio_only_mix_has_no_video_map() {
        let args = build_audio_mix_args(&[track("a.wav", 0.0, 5.0, false)], 5.0, Path::new("a.mp4"));
        let joined = args.join(" ");
        assert!(joined.contains("amix=inputs=1"), "{joined}");
        assert!(!joined.contains("--map") && !joined.contains("0:v"), "{joined}");
        assert!(joined.ends_with("a.mp4"), "{joined}");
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
