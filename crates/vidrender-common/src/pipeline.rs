//! The orchestration loop (大内核.MD §6).
//!
//! parse -> serve composition over loopback -> open backend -> load ->
//! wait_ready -> capture frame range -> feed `vidrender-core` encoder ->
//! finish -> EncodeReport.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use vidrender_core::{
    validate, AudioTrack, EncodeOptions, EncodeReport, Encoder, FrameSpec, FramesDirEncoder,
    PipeEncoder, ProgressCallback,
};

use crate::composition::{frame_count, resolve_composition};
use crate::{input_format, CaptureBackend, CompositionSource, FrameBytes};

/// Which small-kernel encoder to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderMode {
    /// Pipe raw/PNG bytes straight to ffmpeg (default, zero frame files).
    Pipe,
    /// Write PNG frames to a directory first, then encode (debugging / A-B).
    Dir,
}

/// Parameters for one render.
#[derive(Clone)]
pub struct RenderRequest {
    pub html_path: PathBuf,
    pub output: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub duration: Option<f64>,
    pub crf: u8,
    pub encoder: EncoderMode,
    /// Inclusive frame index range `START-END`; `None` renders the whole plan.
    pub frame_range: Option<(u32, u32)>,
    /// Audio tracks parsed from the composition's `<audio>` elements.
    pub tracks: Vec<AudioTrack>,
    pub on_progress: Option<ProgressCallback>,
}

/// Parse a `--frames START-END` string (inclusive, 0-based).
pub fn parse_frame_range(s: &str) -> Result<(u32, u32)> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 2 {
        anyhow::bail!("bad --frames `{s}`, expected START-END (e.g. 0-29)");
    }
    let start = parts[0]
        .parse::<u32>()
        .with_context(|| format!("bad --frames start `{}`", parts[0]))?;
    let end = parts[1]
        .parse::<u32>()
        .with_context(|| format!("bad --frames end `{}`", parts[1]))?;
    if start > end {
        anyhow::bail!("--frames start ({start}) must be <= end ({end})");
    }
    Ok((start, end))
}

/// Both small-kernel encoders behind one value, so the capture loop is identical.
enum ActiveEncoder {
    Pipe(PipeEncoder),
    Dir {
        encoder: FramesDirEncoder,
        frames_dir: PathBuf,
    },
}

impl ActiveEncoder {
    fn start(&mut self, spec: &FrameSpec, output: &Path) -> Result<()> {
        match self {
            ActiveEncoder::Pipe(e) => e.start(spec, output)?,
            ActiveEncoder::Dir { encoder, .. } => encoder.start(spec, output)?,
        }
        Ok(())
    }

    fn write_frame(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            ActiveEncoder::Pipe(e) => e.write_frame(bytes)?,
            ActiveEncoder::Dir { encoder, .. } => encoder.write_frame(bytes)?,
        }
        Ok(())
    }

    fn finish(self) -> Result<EncodeReport> {
        match self {
            ActiveEncoder::Pipe(e) => e.finish().context("finishing encode"),
            ActiveEncoder::Dir { encoder, frames_dir } => {
                let result = encoder.finish().context("finishing encode");
                let _ = std::fs::remove_dir_all(&frames_dir);
                result
            }
        }
    }
}

/// Render a composition to an MP4 and return the finished path.
///
/// The capture backend is supplied by the calling kernel through `make_backend`,
/// which receives the resolved viewport and fps. This keeps the pipeline fully
/// backend-agnostic: the WebView and Chrome kernels each build their own.
pub fn render<B, F>(req: RenderRequest, make_backend: F) -> Result<PathBuf>
where
    B: CaptureBackend,
    F: FnOnce(u32, u32, f64) -> Result<B>,
{
    let source: CompositionSource = resolve_composition(
        &req.html_path,
        req.width,
        req.height,
        req.fps,
        req.duration,
    )?;

    let spec = FrameSpec {
        width: source.width,
        height: source.height,
        fps: source.fps,
        pix_fmt: vidrender_core::PixFmt::Bgra,
        input_format: input_format(),
    };
    validate(&spec)?;

    let total = frame_count(&source);
    let (start, end, expected) = match req.frame_range {
        Some((s, e)) => {
            if e >= total {
                anyhow::bail!(
                    "--frames end {e} is out of range (composition has {total} frames, 0..={})",
                    total - 1
                );
            }
            (s, e, e - s + 1)
        }
        None => (0, total - 1, total),
    };
    // Frame-centred timestamps so frame 0 is not at the exact transition.
    let times: Vec<f64> = (start..=end)
        .map(|i| (i as f64 + 0.5) / spec.fps)
        .collect();

    // M3: frames inside a declared static span reuse the previous capture.
    let mut reuse_prev: Vec<bool> = match source.static_span {
        Some((s, e)) => times.iter().map(|t| *t >= s && *t < e).collect(),
        None => vec![false; times.len()],
    };
    // The first frame of a `--frames` range has no predecessor to reuse.
    if let Some(first) = reuse_prev.first_mut() {
        *first = false;
    }
    let reused = reuse_prev.iter().filter(|reuse| **reuse).count();
    if reused > 0 {
        eprintln!("static span: reusing previous frame for {reused} frames (no screenshot)");
    }

    // Serve the project over loopback so ES modules / relative assets resolve.
    let root = source
        .html_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let file_name = source
        .html_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "index.html".into());
    let server = crate::http_server::Server::serve_dir(root)
        .with_context(|| format!("serving {}", root.display()))?;
    let url = server.url(&file_name);

    // Upstream-style render mode: decode videos to frames before capture and
    // later swap hidden <img> siblings instead of seeking <video>.
    let video_frames = {
        let _t = crate::profile::Timer::new("prepare(video extract)");
        crate::video_frames::prepare(&source.html_path, root, spec.fps)?
    };

    // Open the capture backend supplied by the calling kernel.
    let mut backend = {
        let _t = crate::profile::Timer::new("backend open");
        make_backend(spec.width, spec.height, spec.fps).context("opening capture backend")?
    };
    {
        let _t = crate::profile::Timer::new("backend load");
        backend.load(&url)?;
    }
    if !video_frames.is_empty() {
        backend.evaluate(&video_frames.injection_script())?;
    }
    {
        let _t = crate::profile::Timer::new("backend wait_ready");
        backend.wait_ready(Duration::from_secs(30))?;
    }

    // Audio tracks come from the composition's <audio> elements. In a parallel
    // worker (VIDRENDER_WORKER=1) we render video only — the parent mixes audio
    // once after concat (see parallel.rs), avoiding N duplicated soundtracks.
    let mut tracks = {
        let html = std::fs::read_to_string(&req.html_path)
            .with_context(|| format!("reading {} for audio tracks", req.html_path.display()))?;
        let root = req.html_path.parent().unwrap_or_else(|| Path::new("."));
        crate::parse_audio_tracks(&html, root)
    };
    if !req.tracks.is_empty() {
        // Caller-supplied tracks (e.g. tests) override HTML parsing.
        tracks = req.tracks.clone();
    }
    if std::env::var_os("VIDRENDER_WORKER").is_some() {
        tracks.clear();
    }
    // Start the small kernel's encoder.
    let opts = EncodeOptions {
        crf: req.crf,
        scale: None,
        tracks,
        duration: expected as f64 / spec.fps,
    };
    let mut active = match req.encoder {
        EncoderMode::Pipe => ActiveEncoder::Pipe(PipeEncoder::new(opts, req.on_progress.clone())),
        EncoderMode::Dir => {
            let stem = req
                .output
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "frames".into());
            let frames_dir = req.output.with_file_name(format!("{stem}_frames"));
            let _ = std::fs::remove_dir_all(&frames_dir);
            ActiveEncoder::Dir {
                encoder: FramesDirEncoder::new(&frames_dir, opts, req.on_progress.clone()),
                frames_dir,
            }
        }
    };
    active.start(&spec, &req.output)?;

    let write_result: Result<()> = (|| {
        let mut written = 0u64;
        let _capture_timer = crate::profile::Timer::new("capture_all(total)");
        backend.capture_all(&times, &reuse_prev, &mut |frame: FrameBytes| -> Result<()> {
            let bytes = frame.into_inner();
            active.write_frame(&bytes)?;
            written += 1;
            if reuse_prev[(written - 1) as usize] {
                eprintln!("  frame {written}/{expected} (static reuse)");
            } else if written % 15 == 0 || written == expected as u64 {
                eprintln!("  frame {written}/{expected}");
            }
            Ok(())
        })?;
        Ok(())
    })();

    if let Err(e) = write_result {
        // Best-effort cleanup: kill ffmpeg via PipeEncoder::abort if present,
        // otherwise drop the half-written output file.
        if let ActiveEncoder::Pipe(e) = active {
            let _ = e.abort();
        } else {
            let _ = std::fs::remove_file(&req.output);
        }
        let _ = backend.shutdown();
        return Err(e);
    }

    let report = {
        let _t = crate::profile::Timer::new("encoder finish(ffmpeg wait)");
        active.finish()?
    };
    backend.shutdown()?;

    crate::profile::report();

    if report.frames_written != expected as u64 {
        anyhow::bail!(
            "captured {} frames but the plan wanted {expected}",
            report.frames_written
        );
    }
    Ok(report.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_range_parses() {
        assert_eq!(parse_frame_range("0-29").unwrap(), (0, 29));
        assert_eq!(parse_frame_range("10-10").unwrap(), (10, 10));
    }

    #[test]
    fn frame_range_rejects_bad_input() {
        assert!(parse_frame_range("29").is_err());
        assert!(parse_frame_range("a-b").is_err());
        assert!(parse_frame_range("5-3").is_err());
    }
}
