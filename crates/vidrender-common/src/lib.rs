//! vidrender-common — the shared orchestration layer.
//!
//! Composition parsing, the seek bridge, media-frame strategy, loopback serving
//! and the render pipeline are backend-agnostic. Both the WebView kernel and
//! the Chrome kernel build on this plus `vidrender-core`.

pub mod audio_tracks;
pub mod composition;
pub mod http_server;
pub mod options;
pub mod profile;
pub mod pipeline;
pub mod runtime;
pub mod video_frames;

pub use audio_tracks::parse_audio_tracks;
pub use composition::{frame_count, resolve_composition, RenderPlan};
pub use http_server::Server;
pub use options::{render_with, RenderOptions};
pub use pipeline::{parse_frame_range, render, EncoderMode, RenderRequest};
pub use runtime::{apply_frame_script, bridge_js, ready_script, seek_media_js, seek_script};
pub use video_frames::VideoFrames;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use vidrender_core::InputFormat;

/// Frame-stream format both kernels produce. WebView2 `captureScreenshot` and
/// Chrome CDP both emit PNG, so the small kernel's image2pipe path is used
/// uniformly. (macOS raw-BGRA direct pipe is a follow-up optimization.)
pub fn input_format() -> InputFormat {
    // JPEG is the default screenshot format; the small kernel needs to know so
    // it can pass an explicit -vcodec (image2pipe autodetect fails on tiny flat
    // JPEGs). VIDRENDER_SHOT_FORMAT=png restores the lossless path.
    if std::env::var("VIDRENDER_SHOT_FORMAT").as_deref() == Ok("png") {
        InputFormat::Image2Pipe
    } else {
        InputFormat::Image2PipeJpeg
    }
}

/// Raw pixels from a capture. The small kernel accepts both forms.
#[derive(Debug, Clone)]
pub enum FrameBytes {
    /// PNG-encoded frame (WebView2 / CDP screenshot, `dir` mode).
    Png(Vec<u8>),
    /// JPEG-encoded frame (default screenshot format; VIDRENDER_SHOT_FORMAT=png
    /// opts into the lossless PNG path).
    Jpeg(Vec<u8>),
    /// Raw BGRA pixels (macOS takeSnapshot).
    RawBgra(Vec<u8>),
}

impl FrameBytes {
    pub fn into_inner(self) -> Vec<u8> {
        match self {
            FrameBytes::Png(b) | FrameBytes::Jpeg(b) | FrameBytes::RawBgra(b) => b,
        }
    }
}

/// One capture backend, driven frame by frame.
///
/// Implementations are not `Send`: a browser page belongs to the thread that
/// owns its message loop, so the whole capture loop stays on one thread.
pub trait CaptureBackend {
    /// Load a composition URL and wait until its timelines are registered.
    fn load(&mut self, url: &str) -> anyhow::Result<()>;

    /// Wait until the document is ready to seek (timelines registered).
    fn wait_ready(&mut self, timeout: Duration) -> anyhow::Result<()>;

    /// Seek to `seconds`, wait for the paint, and return the captured frame.
    fn capture_frame(&mut self, frame: u32, seconds: f64) -> anyhow::Result<FrameBytes>;

    /// Capture every timestamp, handing each frame to `on_frame`.
    ///
    /// `reuse_prev[i] == true` means frame `i` lies in a declared static span:
    /// skip the screenshot and hand back a clone of the previous frame's bytes.
    ///
    /// The default drives `capture_frame` one at a time (Windows / Chrome).
    /// macOS overrides this because its event loop owns the WebView and must
    /// run the whole loop at once via `run_return`.
    fn capture_all(
        &mut self,
        times: &[f64],
        reuse_prev: &[bool],
        on_frame: &mut dyn FnMut(FrameBytes) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let caching = reuse_prev.iter().any(|reuse| *reuse);
        let mut cache: Option<FrameBytes> = None;
        for (i, t) in times.iter().enumerate() {
            let bytes = if i > 0 && reuse_prev.get(i).copied().unwrap_or(false) {
                cache
                    .clone()
                    .with_context(|| format!("static frame {i} has no earlier frame to reuse"))?
            } else {
                // A single screenshot can time out; retry once before giving up.
                let bytes = match self.capture_frame(i as u32, *t) {
                    Ok(b) => b,
                    Err(first) => self.capture_frame(i as u32, *t).with_context(|| {
                        format!("frame {i} failed twice; first error: {first:#}")
                    })?,
                };
                if caching {
                    cache = Some(bytes.clone());
                }
                bytes
            };
            let _write_timer = crate::profile::Timer::new("write(ffmpeg stdin)");
            on_frame(bytes)?;
        }
        Ok(())
    }

    /// Evaluate a setup script in the loaded page (e.g. inject render-mode
    /// video frame images). Backends that cannot evaluate default to failing.
    fn evaluate(&mut self, script: &str) -> anyhow::Result<()> {
        let _ = script;
        anyhow::bail!("this capture backend cannot evaluate page scripts")
    }

    /// End the session.
    fn shutdown(self) -> anyhow::Result<()>;
}

/// Metadata resolved from the composition plus CLI overrides.
#[derive(Debug, Clone)]
pub struct CompositionSource {
    pub html_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    /// Explicitly declared static span `[start, end)`; frames inside reuse
    /// the previously captured frame bytes (no WebView screenshot).
    pub static_span: Option<(f64, f64)>,
}
