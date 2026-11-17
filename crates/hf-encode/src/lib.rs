//! Encoding: hand captured frames to FFmpeg, which owns compression.
//!
//! Frames arrive as encoded PNGs (that is what both CDP `Page.captureScreenshot`
//! and WebView2 `CapturePreview` produce), so they are streamed to FFmpeg's
//! `image2pipe` demuxer and decoded there. Re-encoding in Rust is possible but
//! buys nothing: FFmpeg is already a hard requirement upstream, and H.264 at
//! this quality needs a real encoder.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

use anyhow::{bail, Context, Result};

/// Encoder settings that affect the picture.
#[derive(Debug, Clone)]
pub struct EncodeOptions {
    /// Force an output size. `None` keeps whatever size the frames are.
    pub scale: Option<(u32, u32)>,
    /// Frames per second the frames were captured at.
    pub fps: f64,
    /// x264 constant rate factor. Lower is better and bigger.
    pub crf: u8,
    /// x264 speed/quality tradeoff.
    pub preset: String,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            scale: None,
            fps: 30.0,
            crf: 18,
            preset: "veryfast".to_string(),
        }
    }
}

/// A running FFmpeg process fed one PNG per frame.
pub struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
    output: PathBuf,
    frames: u64,
}

impl Encoder {
    /// Start FFmpeg, writing the result to `output`.
    pub fn spawn(output: &Path, opts: &EncodeOptions) -> Result<Self> {
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }

        let mut command = Command::new("ffmpeg");
        command
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            // Input: a stream of PNG files arriving on stdin.
            .args(["-f", "image2pipe", "-c:v", "png"])
            .args(["-framerate", &format!("{}", opts.fps)])
            .args(["-i", "-"]);
        if let Some((width, height)) = opts.scale {
            command.args(["-vf", &format!("scale={width}:{height}")]);
        }
        command
            .args(["-an"])
            .args(["-c:v", "libx264"])
            .args(["-preset", &opts.preset])
            .args(["-crf", &opts.crf.to_string()])
            .args(["-pix_fmt", "yuv420p"])
            .args(["-movflags", "+faststart"])
            .arg(output);

        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                "spawning ffmpeg — is it installed and on PATH? (`hf doctor` checks this)"
            })?;

        let stdin = child
            .stdin
            .take()
            .context("ffmpeg did not expose a stdin pipe")?;

        Ok(Self {
            child,
            stdin: Some(stdin),
            output: output.to_path_buf(),
            frames: 0,
        })
    }

    /// Append one PNG-encoded frame.
    pub fn write_png(&mut self, png: &[u8]) -> Result<()> {
        let stdin = self.stdin.as_mut().context("encoder already finished")?;
        stdin
            .write_all(png)
            .with_context(|| format!("feeding frame {} to ffmpeg", self.frames))?;
        self.frames += 1;
        Ok(())
    }

    /// Number of frames accepted so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Close the pipe, wait for FFmpeg, and report where the video landed.
    pub fn finish(mut self) -> Result<PathBuf> {
        // FFmpeg only flushes once the input stream ends.
        drop(self.stdin.take());

        let output = self
            .child
            .wait_with_output()
            .context("waiting for ffmpeg")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "ffmpeg exited with {}: {}",
                output.status,
                stderr.trim().lines().last().unwrap_or("(no output)")
            );
        }
        if self.frames == 0 {
            bail!(
                "no frames were written, so {} has no video",
                self.output.display()
            );
        }
        Ok(self.output)
    }
}
