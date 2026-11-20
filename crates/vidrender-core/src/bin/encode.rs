//! `vidrender-encode` — the small kernel's spawn entry point (小内核.MD §6).
//!
//! Electron (or any consumer) spawns this with frame specs, writes raw frame
//! bytes to stdin, and reads JSON progress lines from stderr. No frames are
//! generated here — timing and seeking belong to the caller.

use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use vidrender_core::{
    validate, AudioTrack, EncodeError, EncodeOptions, Encoder, FrameSpec, InputFormat, PipeEncoder,
    PixFmt, ProgressCallback, ProgressEvent,
};

#[derive(Parser, Debug)]
#[command(name = "vidrender-encode", version, about = "Frame bytes on stdin -> ffmpeg -> MP4")]
struct Args {
    #[arg(long)]
    width: u32,
    #[arg(long)]
    height: u32,
    #[arg(long)]
    fps: f64,
    /// bgra (default, macOS实测) or rgba
    #[arg(long, default_value = "bgra")]
    pix_fmt: String,
    /// raw = rawvideo stdin; png = image2pipe stdin
    #[arg(long, default_value = "raw", value_name = "raw|png")]
    input_format: String,
    #[arg(long)]
    output: PathBuf,
    /// Output normalization, e.g. 1920x1080 (Retina)
    #[arg(long, value_name = "WxH")]
    scale: Option<String>,
    #[arg(long, default_value_t = 18)]
    crf: u8,
    /// Optional audio file to mux into the output (looped to fill the film by default).
    #[arg(long)]
    audio: Option<PathBuf>,
    /// Do not loop the audio when it is shorter than the video.
    #[arg(long, default_value_t = false)]
    no_loop: bool,
}

/// Exit codes: 0 success, 2 argument/spec error, 3 ffmpeg failure.
fn exit_code(err: &EncodeError) -> i32 {
    match err {
        EncodeError::InvalidSpec(_) | EncodeError::NotStarted | EncodeError::Finished => 2,
        _ => 3,
    }
}

fn emit(event: impl serde::Serialize) {
    if let Ok(line) = serde_json::to_string(&event) {
        eprintln!("{line}");
    }
}

fn parse_scale(s: &str) -> Result<(u32, u32), EncodeError> {
    let parts: Vec<&str> = s.split('x').collect();
    if parts.len() != 2 {
        return Err(EncodeError::InvalidSpec(format!(
            "bad --scale `{s}`, expected WxH"
        )));
    }
    let w = parts[0]
        .parse::<u32>()
        .map_err(|_| EncodeError::InvalidSpec(format!("bad --scale width `{}`", parts[0])))?;
    let h = parts[1]
        .parse::<u32>()
        .map_err(|_| EncodeError::InvalidSpec(format!("bad --scale height `{}`", parts[1])))?;
    Ok((w, h))
}

fn run() -> Result<(), EncodeError> {
    let args = Args::parse();

    let pix_fmt: PixFmt = args.pix_fmt.parse()?;
    let input_format = match args.input_format.to_ascii_lowercase().as_str() {
        "raw" | "rawvideo" => InputFormat::RawVideo,
        "png" | "image2pipe" => InputFormat::Image2Pipe,
        other => {
            return Err(EncodeError::InvalidSpec(format!(
                "unknown --input-format `{other}`, expected raw|png"
            )))
        }
    };

    let spec = FrameSpec {
        width: args.width,
        height: args.height,
        fps: args.fps,
        pix_fmt,
        input_format,
    };
    validate(&spec)?;

    // The small kernel has no composition HTML, so its single --audio is
    // wrapped as one AudioTrack (the HTML-driven multi-track path belongs to
    // the big kernels). duration=0 leaves the mix unpadded.
    let tracks: Vec<AudioTrack> = match &args.audio {
        Some(path) => {
            if !path.is_file() {
                return Err(EncodeError::InvalidSpec(format!(
                    "audio file not found: {}",
                    path.display()
                )));
            }
            vec![AudioTrack {
                path: path.clone(),
                start: 0.0,
                end: 0.0,
                media_start: 0.0,
                rate: 1.0,
                looped: !args.no_loop,
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                from_video: false,
            }]
        }
        None => Vec::new(),
    };
    let opts = EncodeOptions {
        crf: args.crf,
        scale: match &args.scale {
            Some(s) => Some(parse_scale(s)?),
            None => None,
        },
        tracks,
        duration: 0.0,
    };

    // Every progress event is a JSON line on stderr.
    let cb: ProgressCallback = Arc::new(|ev: ProgressEvent| emit(ev));

    let mut encoder = PipeEncoder::new(opts, Some(cb));
    encoder.start(&spec, &args.output)?;

    // Read frames from stdin. Raw mode has a fixed frame size; image2pipe mode
    // streams PNG bytes of arbitrary length.
    let stdin = io::stdin();
    let mut locked = stdin.lock();

    let result: Result<(), EncodeError> = (|| {
        if input_format == InputFormat::RawVideo {
            let frame_size = (spec.width as usize)
                .checked_mul(spec.height as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| EncodeError::InvalidSpec("frame size overflow".into()))?;
            let mut buf = vec![0u8; frame_size];
            loop {
                // read() may return fewer bytes than requested; accumulate a
                // full frame before writing.
                let mut filled = 0usize;
                while filled < frame_size {
                    let n = locked.read(&mut buf[filled..])?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
                if filled == 0 {
                    break;
                }
                if filled != frame_size {
                    return Err(EncodeError::InvalidSpec(format!(
                        "stdin ended mid-frame: got {filled} bytes, expected {frame_size}"
                    )));
                }
                encoder.write_frame(&buf)?;
            }
        } else {
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = locked.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                encoder.write_frame(&buf[..n])?;
            }
        }
        Ok(())
    })();

    if let Err(e) = result {
        // stdin ended prematurely or a write failed: kill ffmpeg, drop the half file.
        let _ = encoder.abort();
        return Err(e);
    }

    let report = encoder.finish()?;
    emit(serde_json::json!({
        "event": "done",
        "path": report.path.to_string_lossy(),
        "frames": report.frames_written,
        "duration": report.duration_secs,
    }));
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        emit(serde_json::json!({ "event": "error", "message": e.to_string() }));
        std::process::exit(exit_code(&e));
    }
}
