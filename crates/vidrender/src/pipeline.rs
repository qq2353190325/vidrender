//! The orchestration loop (大内核.MD §6).
//!
//! parse -> serve composition over loopback -> open backend -> load ->
//! wait_ready -> for each frame capture -> feed `vidrender-core` encoder ->
//! finish -> EncodeReport.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vidrender_core::{
    validate, EncodeOptions, Encoder, FrameSpec, PipeEncoder, ProgressCallback,
};

use crate::capture::input_format;
use crate::composition::{frame_count, resolve_composition};
use crate::{CaptureBackend, CompositionSource, FrameBytes, SystemWebViewBackend};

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
    pub on_progress: Option<ProgressCallback>,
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
    let times: Vec<f64> = (0..total)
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
    };
    let mut encoder = PipeEncoder::new(opts, req.on_progress.clone());
    encoder.start(&spec, &req.output)?;

    let write_result: Result<()> = (|| {
        let mut written = 0u64;
        backend.capture_all(&times, &mut |frame: FrameBytes| -> Result<()> {
            let bytes = frame.into_inner();
            encoder.write_frame(&bytes)?;
            written += 1;
            if written % 15 == 0 {
                eprintln!("  frame {written}/{total}");
            }
            Ok(())
        })?;
        Ok(())
    })();

    if let Err(e) = write_result {
        let _ = encoder.abort();
        let _ = backend.shutdown();
        return Err(e);
    }

    let report = encoder.finish().context("finishing encode")?;
    backend.shutdown()?;

    if report.frames_written != total as u64 {
        anyhow::bail!(
            "captured {} frames but the plan wanted {total}",
            report.frames_written
        );
    }
    Ok(report.path)
}
