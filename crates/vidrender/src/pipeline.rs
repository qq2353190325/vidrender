//! The orchestration loop (大内核.MD §6).
//!
//! parse -> serve composition over loopback -> open backend -> load ->
//! wait_ready -> capture frame range -> feed `vidrender-core` encoder ->
//! finish -> EncodeReport.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vidrender_core::{
    validate, EncodeOptions, EncodeReport, Encoder, FrameSpec, FramesDirEncoder, PipeEncoder,
    ProgressCallback,
};

use crate::capture::input_format;
use crate::composition::{frame_count, resolve_composition};
use crate::{CaptureBackend, CompositionSource, FrameBytes, SystemWebViewBackend};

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
    /// Optional audio file to mux (looped to fill the film by default).
    pub audio: Option<PathBuf>,
    pub loop_audio: bool,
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
pub fn render(req: RenderRequest) -> Result<PathBuf> {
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
    let server = hf_server::Server::serve_dir(root)
        .with_context(|| format!("serving {}", root.display()))?;
    let url = server.url(&file_name);

    // Open the platform backend.
    let mut backend = SystemWebViewBackend::new(spec.width, spec.height, spec.fps)
        .context("opening system WebView backend")?;
    backend.load(&url)?;
    backend.wait_ready(std::time::Duration::from_secs(30))?;

    // Start the small kernel's encoder.
    let opts = EncodeOptions {
        crf: req.crf,
        scale: None,
        audio: req.audio.clone(),
        loop_audio: req.loop_audio,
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
        backend.capture_all(&times, &mut |frame: FrameBytes| -> Result<()> {
            let bytes = frame.into_inner();
            active.write_frame(&bytes)?;
            written += 1;
            if written % 15 == 0 || written == expected as u64 {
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

    let report = active.finish()?;
    backend.shutdown()?;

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
