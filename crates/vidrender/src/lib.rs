//! vidrender — the big kernel (大内核.MD).
//!
//! System WebView captures a composition frame by frame; encoding is delegated
//! to `vidrender-core` (the small kernel). One `CaptureBackend` trait, one
//! platform implementation each for Windows (WebView2 / CDP) and macOS
//! (WKWebView / takeSnapshot).

mod capture;
mod composition;
mod pipeline;
mod runtime;

pub use capture::{input_format, SystemWebViewBackend};
pub use composition::{resolve_composition, RenderPlan};
pub use pipeline::{parse_frame_range, render, EncoderMode, RenderRequest};
pub use runtime::{bridge_js, seek_script};

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;

/// Raw pixels from a capture. The small kernel accepts both forms.
#[derive(Debug, Clone)]
pub enum FrameBytes {
    /// PNG-encoded frame (Windows CDP screenshot / `dir` mode).
    Png(Vec<u8>),
    /// Raw BGRA pixels (macOS takeSnapshot).
    RawBgra(Vec<u8>),
}

impl FrameBytes {
    pub fn into_inner(self) -> Vec<u8> {
        match self {
            FrameBytes::Png(b) | FrameBytes::RawBgra(b) => b,
        }
    }
}

/// One platform WebView, hidden, driven frame by frame.
///
/// Implementations are not `Send`: a WebView belongs to the thread that owns
/// its message loop, so the whole capture loop stays on one thread.
pub trait CaptureBackend {
    /// Load a composition URL and wait until its timelines are registered.
    fn load(&mut self, url: &str) -> anyhow::Result<()>;

    /// Wait until the document is ready to seek (timelines registered).
    fn wait_ready(&mut self, timeout: Duration) -> anyhow::Result<()>;

    /// Seek to `seconds`, wait for the paint, and return the captured frame.
    fn capture_frame(&mut self, frame: u32, seconds: f64) -> anyhow::Result<FrameBytes>;

    /// Capture every timestamp, handing each frame to `on_frame`.
    ///
    /// The default drives `capture_frame` one at a time (Windows). macOS
    /// overrides this because its event loop owns the WebView and must run the
    /// whole loop at once via `run_return`.
    fn capture_all(
        &mut self,
        times: &[f64],
        on_frame: &mut dyn FnMut(FrameBytes) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        for (i, t) in times.iter().enumerate() {
            // A single screenshot can time out; retry once before giving up
            // (大内核.MD §6).
            let bytes = match self.capture_frame(i as u32, *t) {
                Ok(b) => b,
                Err(first) => self
                    .capture_frame(i as u32, *t)
                    .with_context(|| format!("frame {i} failed twice; first error: {first:#}"))?,
            };
            on_frame(bytes)?;
        }
        Ok(())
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
}
