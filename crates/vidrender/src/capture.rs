//! The platform capture backends behind one `CaptureBackend` trait.
//!
//! Windows: a hidden WebView2 on an off-screen window, CDP `Runtime.evaluate`
//! (seek + two rAF) and `Page.captureScreenshot` -> PNG.
//! macOS: a hidden WKWebView, seek bridge + `takeSnapshot` -> raw BGRA.

use vidrender_core::InputFormat;

/// Frame-stream format this platform produces. Both backends currently emit PNG
/// (Windows CDP screenshot, macOS takeSnapshot -> NSBitmapImageRep), so the
/// small kernel's image2pipe path is used uniformly. Raw-BGRA direct pipe on
/// macOS is a follow-up optimization.
pub fn input_format() -> InputFormat {
    InputFormat::Image2Pipe
}

#[cfg(windows)]
mod win32;
#[cfg(windows)]
pub use win32::SystemWebViewBackend;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::SystemWebViewBackend;

/// No supported system WebView on this target.
#[cfg(not(any(windows, target_os = "macos")))]
pub struct SystemWebViewBackend;
#[cfg(not(any(windows, target_os = "macos")))]
impl CaptureBackend for SystemWebViewBackend {
    fn load(&mut self, _url: &str) -> anyhow::Result<()> {
        anyhow::bail!("system WebView capture is not supported on this platform")
    }
    fn wait_ready(&mut self, _timeout: Duration) -> anyhow::Result<()> {
        anyhow::bail!("unsupported platform")
    }
    fn capture_frame(&mut self, _frame: u32, _seconds: f64) -> anyhow::Result<FrameBytes> {
        anyhow::bail!("unsupported platform")
    }
    fn shutdown(self) -> anyhow::Result<()> {
        Ok(())
    }
}
