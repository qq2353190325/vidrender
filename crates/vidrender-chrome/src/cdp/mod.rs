//! The capture seam.
//!
//! Rendering is the same on every platform: load a composition, move the
//! playhead, grab the pixels, hand them to the encoder. Only the middle steps
//! are platform specific, so they live behind [`Surface`].
//!
//! | platform | webview | capture |
//! | --- | --- | --- |
//! | Windows | WebView2 | CDP `Page.captureScreenshot` via `CallDevToolsProtocolMethod` |
//! | macOS | WKWebView | `takeSnapshot(with:completionHandler:)` |
//! | Linux | WebKitGTK | `webkit_web_view_get_snapshot` |
//!
//! Nothing here downloads a browser: the point is to use the WebView the
//! operating system already ships.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Reply to one beginFrame tick.
#[derive(Debug, Clone)]
pub struct BeginFrameResult {
    /// Whether the compositor had new damage to paint.
    pub has_damage: bool,
    /// Base64 PNG when the tick requested a screenshot.
    pub screenshot_base64: Option<String>,
}

/// Which engine captures the frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// A pinned Chromium driven over CDP. Complete protocol, real headless,
    /// reproducible — the baseline the WebView2 backend is measured against.
    Chromium,
    /// The WebView the operating system already ships (WebView2 on Windows).
    SystemWebView,
}

mod chromium;

/// One platform WebView, hidden, driven frame by frame.
///
/// Implementations are not `Send`: a WebView belongs to the thread that owns
/// its message loop, so the whole capture loop stays on that thread.
pub trait Surface {
    /// Point the WebView at `url` and wait until the document has loaded.
    fn load(&mut self, url: &str) -> Result<()>;

    /// Resize the viewport, in CSS pixels.
    fn set_viewport(&mut self, width: u32, height: u32) -> Result<()>;

    /// Move every registered timeline to `seconds` and wait for the resulting
    /// frame to be painted.
    ///
    /// Returning means "the pixels for that timestamp are on screen"; the
    /// caller may capture immediately.
    fn seek(&mut self, seconds: f64) -> Result<()>;

    /// One `HeadlessExperimental.beginFrame` tick. `screenshot` asks CDP for
    /// the composited PNG in the reply; `no_display_updates` is used for
    /// warm-up ticks that must not paint.
    fn begin_frame_enable(&mut self) -> Result<()> {
        anyhow::bail!("beginFrame is not supported by this surface")
    }

    fn begin_frame(
        &mut self,
        frame_time_ticks: u64,
        interval_ms: f64,
        no_display_updates: bool,
        screenshot: bool,
    ) -> Result<BeginFrameResult> {
        let _ = (frame_time_ticks, interval_ms, no_display_updates, screenshot);
        anyhow::bail!("beginFrame is not supported by this surface")
    }

    /// Evaluate a host-provided script, awaiting a returned Promise. Used by
    /// the big kernel to inject its media/clip-aware seek bridge.
    fn evaluate(&mut self, script: &str) -> Result<()> {
        let _ = script;
        anyhow::bail!("this surface does not support arbitrary script evaluation")
    }

    /// Seek with a host-provided script rather than [`Surface::seek`].
    fn seek_with(&mut self, script: &str) -> Result<()> {
        self.evaluate(script)
    }

    /// Capture the current frame as a PNG.
    fn capture_png(&mut self) -> Result<Vec<u8>>;

    /// Capture the current frame as a JPEG (opt-in faster path). Default
    /// implementations fall back to PNG so other surfaces need no change.
    fn capture_jpeg(&mut self) -> Result<Vec<u8>> {
        self.capture_png()
    }
}

/// The script that moves the playhead and then waits for the paint.
///
/// It evaluates to a promise, so the host can await it over CDP
/// (`Runtime.evaluate` with `awaitPromise: true`) instead of guessing how long
/// a frame takes. Two animation frames is the tightest wait that reliably
/// covers style, layout and compositor work.
pub fn seek_script(seconds: f64) -> String {
    format!(
        "new Promise((resolve) => {{
  const t = {seconds};
  const timelines = (window.__timelines || {{}});
  for (const key of Object.keys(timelines)) {{
    const timeline = timelines[key];
    if (timeline && typeof timeline.time === 'function') timeline.time(t);
  }}
  requestAnimationFrame(() => requestAnimationFrame(() => resolve(true)));
}})"
    )
}

/// What to capture, and where the PNGs go.
pub struct CaptureRequest<'a> {
    /// Page URL, usually the local server's address.
    pub url: &'a str,
    /// Which engine captures the frames.
    pub engine: Engine,
    /// Viewport width in CSS pixels.
    pub width: u32,
    /// Viewport height in CSS pixels.
    pub height: u32,
    /// One timestamp per frame, in seconds.
    pub times: Vec<f64>,
    /// Directory that receives `frame_0001.png`, `frame_0002.png`, …
    pub out_dir: PathBuf,
}

/// Walk the playhead once and write one PNG per timestamp.
///
/// Frames land on disk rather than going straight into the encoder so a failed
/// render leaves inspectable evidence, and so frame-level checks (does the
/// picture actually change?) can run without re-rendering.
pub fn capture_frames(request: CaptureRequest<'_>) -> Result<Vec<PathBuf>> {
    if request.times.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(&request.out_dir)
        .with_context(|| format!("creating {}", request.out_dir.display()))?;

    let mut surface = open(request.engine, request.url, request.width, request.height)?;
    surface.load(request.url)?;

    let mut written = Vec::with_capacity(request.times.len());
    for (index, seconds) in request.times.iter().enumerate() {
        surface.seek(*seconds)?;
        let png = surface.capture_png()?;
        let path = request.out_dir.join(format!("frame_{:04}.png", index + 1));
        std::fs::write(&path, &png).with_context(|| format!("writing {}", path.display()))?;
        written.push(path);
        if index % 15 == 0 {
            print!("\r  captured {}/{}", index + 1, request.times.len());
        }
    }
    println!(
        "\r  captured {}/{}",
        request.times.len(),
        request.times.len()
    );

    Ok(written)
}

/// Open the requested engine for this host.
///
/// # Errors
/// Fails when no browser can be found or started for `Engine::Chromium`, and
/// when the requested engine has not been built into the binary.
pub fn open(engine: Engine, url: &str, width: u32, height: u32) -> Result<Box<dyn Surface>> {
    match engine {
        Engine::Chromium => {
            let browser = chromium::find_browser()?;
            chromium::ChromiumSurface::open(&browser, width, height)
                .map(|surface| Box::new(surface) as Box<dyn Surface>)
        }
        Engine::SystemWebView => system_webview(url, width, height),
    }
}

fn system_webview(url: &str, width: u32, height: u32) -> Result<Box<dyn Surface>> {
    let _ = (url, width, height);
    anyhow::bail!(
        "the system WebView backend is not available in this crate; \
         use the `vidrender-webview` crate for system WebView capture"
    )
}

/// Path to the browser this crate would launch: explicit override, cached
/// download, then a system Chrome/Edge. Used by the server kernel to decide
/// whether a browser needs to be installed first.
pub fn browser_path() -> Result<std::path::PathBuf> {
    chromium::find_browser().map(|browser| browser.path)
}

/// Path to a browser shipped with the Chrome-bundled release package.
pub fn bundled_browser_path() -> Option<std::path::PathBuf> {
    chromium::bundled_browser_path()
}

/// Decode standard base64 (CDP screenshot payloads).
pub fn decode_base64(input: &str) -> Result<Vec<u8>> {
    base64_decode(input)
}

/// Where the JSON payload of a CDP screenshot response starts being the image.
pub(crate) fn extract_data_field(json: &str) -> Result<&str> {
    const KEY: &str = "\"data\":\"";
    let start = json
        .find(KEY)
        .with_context(|| format!("CDP response had no {KEY}: {}", truncate(json)))?
        + KEY.len();
    let rest = &json[start..];
    let end = rest
        .find('"')
        .context("CDP screenshot payload was unterminated")?;
    Ok(&rest[..end])
}

pub(crate) fn truncate(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(200).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Decode standard base64.
///
/// Hand-written so the capture path pulls in no extra crate: the only base64
/// on it is a screenshot payload, and the alphabet has no surprises.
pub(crate) fn base64_decode(input: &str) -> Result<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        Some(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }

    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut chunk = [0u8; 4];
    let mut count = 0usize;

    for byte in bytes {
        if byte == b'=' {
            break;
        }
        chunk[count] = value(byte)
            .with_context(|| format!("invalid base64 byte 0x{byte:02x} in screenshot payload"))?;
        count += 1;
        if count == 4 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
            out.push((chunk[2] << 6) | chunk[3]);
            count = 0;
        }
    }

    match count {
        0 => {}
        2 => out.push((chunk[0] << 2) | (chunk[1] >> 4)),
        3 => {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        _ => anyhow::bail!("truncated base64 screenshot payload"),
    }

    Ok(out)
}

/// Escape a string for embedding in JSON.
pub(crate) fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Directory that receives frames for a project.
pub fn frames_dir(project_dir: &Path) -> PathBuf {
    project_dir.join("out").join("frames")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_script_targets_every_registered_timeline() {
        let script = seek_script(1.5);
        assert!(script.contains("window.__timelines"));
        assert!(script.contains("const t = 1.5"));
        assert!(script.contains("timeline.time(t)"));
        assert!(script.contains("requestAnimationFrame"));
    }

    #[test]
    fn seek_script_returns_a_promise_so_the_paint_can_be_awaited() {
        assert!(seek_script(0.0).starts_with("new Promise"));
    }

    #[test]
    fn base64_round_trips_a_known_payload() {
        // "Man" is the canonical three-byte example.
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
    }

    #[test]
    fn base64_ignores_whitespace_and_rejects_garbage() {
        assert_eq!(base64_decode("TW Fu").unwrap(), b"Man");
        assert!(base64_decode("!!!!").is_err());
    }

    #[test]
    fn json_string_escapes_what_would_break_the_payload() {
        assert_eq!(json_string("a\"b"), r#""a\"b""#);
        assert_eq!(json_string("a\nb"), r#""a\nb""#);
    }

    #[test]
    fn the_data_field_is_extracted_from_a_cdp_response() {
        let json = r#"{"data":"iVBORw0KGgo="}"#;
        assert_eq!(extract_data_field(json).unwrap(), "iVBORw0KGgo=");
    }

    #[test]
    fn a_response_without_data_is_an_error_not_a_panic() {
        assert!(extract_data_field(r#"{"error":"boom"}"#).is_err());
    }
}
