//! vidrender — the WebView kernel (大内核.MD).
//!
//! System WebView (WebView2 on Windows, WKWebView on macOS) captures a
//! composition frame by frame. Composition parsing, the seek bridge, media
//! frame strategy, loopback serving and the render pipeline come from
//! `vidrender-common`; encoding from `vidrender-core`. The Chrome kernel is a
//! separate crate built on the same two foundations.

mod capture;

pub use capture::SystemWebViewBackend;
pub use vidrender_common::{
    parse_frame_range, render, CaptureBackend, EncoderMode, FrameBytes, RenderRequest,
};

use std::path::PathBuf;

use anyhow::Context;

/// Render a composition through the system WebView backend.
pub fn render_webview(req: RenderRequest) -> anyhow::Result<PathBuf> {
    render(req, |width, height, fps| {
        SystemWebViewBackend::new(width, height, fps).context("opening system WebView backend")
    })
}
