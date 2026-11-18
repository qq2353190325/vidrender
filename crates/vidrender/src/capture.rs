//! The system WebView backend behind the shared `CaptureBackend` trait.
//!
//! Windows: a hidden WebView2 on an off-screen window, CDP `Runtime.evaluate`
//! (seek + two rAF) and `Page.captureScreenshot` -> PNG.
//! macOS: a hidden WKWebView, seek bridge + `takeSnapshot` -> raw BGRA.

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
impl SystemWebViewBackend {
    pub fn new(_width: u32, _height: u32, _fps: f64) -> Self {
        Self
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl vidrender_common::CaptureBackend for SystemWebViewBackend {
    fn load(&mut self, _url: &str) -> anyhow::Result<()> {
        anyhow::bail!("system WebView capture is not supported on this platform")
    }
    fn wait_ready(&mut self, _timeout: std::time::Duration) -> anyhow::Result<()> {
        anyhow::bail!("unsupported platform")
    }
    fn capture_frame(
        &mut self,
        _frame: u32,
        _seconds: f64,
    ) -> anyhow::Result<vidrender_common::FrameBytes> {
        anyhow::bail!("unsupported platform")
    }
    fn shutdown(self) -> anyhow::Result<()> {
        Ok(())
    }
}
