//! Chrome kernel: CDP client + headless-shell capture backend.
//!
//! Shells (CLI / HTTP) call `render_chrome()` with backend-agnostic options.
//! The shared pipeline and `CaptureBackend` trait live in `vidrender-common`.

pub mod backend;
pub mod capture;
pub mod cdp;
pub mod shell;

use std::path::PathBuf;

use anyhow::Result;
use vidrender_common::{render_with, RenderOptions};

pub use backend::{ActiveBackend, ChromeBackend, ChromeBeginFrameBackend};

/// Which Chrome capture mode to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromeBackendKind {
    /// CDP `HeadlessExperimental.beginFrame` with a screenshot fallback.
    BeginFrame,
    /// CDP `Page.captureScreenshot` only.
    Screenshot,
}

/// Render a composition through the Chrome headless-shell backend.
pub fn render_chrome(options: RenderOptions, kind: ChromeBackendKind) -> Result<PathBuf> {
    let browser = shell::ensure_browser()?;
    eprintln!("browser: {}", browser.display());

    render_with(options, move |width, height, fps| -> Result<ActiveBackend> {
        Ok(match kind {
            ChromeBackendKind::BeginFrame => {
                ActiveBackend::ChromeBeginFrame(ChromeBeginFrameBackend::new(width, height, fps))
            }
            ChromeBackendKind::Screenshot => {
                ActiveBackend::Chrome(ChromeBackend::new(width, height))
            }
        })
    })
}
