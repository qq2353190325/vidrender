//! Encoder trait and its two implementations (小内核.MD §3).
//!
//! - `PipeEncoder` — feeds raw frames straight into ffmpeg's stdin (the main path).
//! - `FramesDirEncoder` — writes frames to a directory as PNG, then lets ffmpeg
//!   read `frame_%06d.png` (debugging / A-B comparison against pipe mode).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};

use crate::ffmpeg::{build_args, build_dir_args, drain_stderr, spawn, ProgressCallback};
use crate::frames::{validate, EncodeOptions, EncodeReport, FrameSpec, InputFormat};
use crate::{EncodeError, Result};

/// The encoding contract. Rendering is entirely the caller's responsibility:
/// this trait only accepts bytes in order and reports the finished video.
pub trait Encoder {
    /// Spawn ffmpeg and start the stderr drain thread.
    fn start(&mut self, spec: &FrameSpec, output: &Path) -> Result<()>;
    /// Blocking write of one frame. Pipe backpressure is natural flow control.
    fn write_frame(&mut self, bytes: &[u8]) -> Result<()>;
    /// Close stdin, join the drain thread, wait for ffmpeg, verify the artifact.
    fn finish(self) -> Result<EncodeReport>;
}

/// State shared by both encoders' `finish`.
struct Running {
    child: Child,
    drain: std::thread::JoinHandle<Vec<String>>,
    spec: FrameSpec,
    output: PathBuf,
    frames: u64,
}

impl Running {
    fn into_report(mut self, mut stdin: Option<ChildStdin>) -> Result<EncodeReport> {
        // EOF: ffmpeg only flushes once the input stream ends.
        drop(stdin.take());

        let stderr_tail = self.drain.join().unwrap_or_default();
        let status = self.child.wait()?;
        let code = status.code().unwrap_or(-1);

        if !status.success() {
            let tail = stderr_tail.last().cloned().unwrap_or_default();
            return Err(EncodeError::Ffmpeg {
                code,
                stderr: tail,
            });
        }
        if self.frames == 0 {
            return Err(EncodeError::NoFrames);
        }
        if !self.output.exists() {
            return Err(EncodeError::InvalidSpec(format!(
                "ffmpeg exited successfully but {} is missing",
                self.output.display()
            )));
        }

        Ok(EncodeReport {
            path: self.output,
            frames_written: self.frames,
            duration_secs: self.frames as f64 / self.spec.fps,
            ffmpeg_exit: code,
        })
    }
}

/// PipeEncoder: raw/encoded frame bytes go straight into ffmpeg's stdin.
/// Nothing is written to disk except the final MP4.
pub struct PipeEncoder {
    opts: EncodeOptions,
    on_progress: Option<ProgressCallback>,
    stdin: Option<ChildStdin>,
    running: Option<Running>,
}

impl PipeEncoder {
    pub fn new(opts: EncodeOptions, on_progress: Option<ProgressCallback>) -> Self {
        Self {
            opts,
            on_progress,
            stdin: None,
            running: None,
        }
    }

    /// Abort an in-flight encode: kill ffmpeg and remove the half-written file.
    /// Used when the frame stream ends prematurely (小内核.MD §6).
    pub fn abort(mut self) -> Result<()> {
        drop(self.stdin.take());
        if let Some(mut running) = self.running.take() {
            let _ = running.child.kill();
            let _ = running.drain.join();
            let _ = running.child.wait();
            if running.output.exists() {
                std::fs::remove_file(&running.output)?;
            }
        }
        Ok(())
    }
}

impl Encoder for PipeEncoder {
    fn start(&mut self, spec: &FrameSpec, output: &Path) -> Result<()> {
        validate(spec)?;
        if self.running.is_some() {
            return Err(EncodeError::InvalidSpec("encoder already started".into()));
        }
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let args = build_args(spec, &self.opts, output);
        let mut child = spawn(&args)?;
        let stdin = child.stdin.take().ok_or(EncodeError::NotStarted)?;
        let stderr = child.stderr.take().ok_or(EncodeError::NotStarted)?;
        let drain = drain_stderr(stderr, self.on_progress.clone());

        self.running = Some(Running {
            child,
            drain,
            spec: spec.clone(),
            output: output.to_path_buf(),
            frames: 0,
        });
        self.stdin = Some(stdin);
        Ok(())
    }

    fn write_frame(&mut self, bytes: &[u8]) -> Result<()> {
        let running = self.running.as_mut().ok_or(EncodeError::NotStarted)?;
        let stdin = self.stdin.as_mut().ok_or(EncodeError::NotStarted)?;

        if running.spec.input_format == InputFormat::RawVideo {
            let expected = (running.spec.width as usize)
                .checked_mul(running.spec.height as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| EncodeError::InvalidSpec("frame size overflow".into()))?;
            if bytes.len() != expected {
                return Err(EncodeError::InvalidSpec(format!(
                    "raw frame is {} bytes, expected {} ({}x{}x4)",
                    bytes.len(),
                    expected,
                    running.spec.width,
                    running.spec.height
                )));
            }
        }

        stdin.write_all(bytes)?;
        running.frames += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<EncodeReport> {
        let running = self.running.take().ok_or(EncodeError::NotStarted)?;
        running.into_report(self.stdin.take())
    }
}

/// FramesDirEncoder: write each frame as `frame_%06d.png` into a directory,
/// then run ffmpeg over the sequence once at `finish`. Kept for A/B comparison
/// with the pipe path (小内核.MD §9 PSNR ≥ 40dB).
pub struct FramesDirEncoder {
    opts: EncodeOptions,
    on_progress: Option<ProgressCallback>,
    dir: PathBuf,
    frames: u64,
    spec: Option<FrameSpec>,
    output: Option<PathBuf>,
}

impl FramesDirEncoder {
    pub fn new(dir: impl Into<PathBuf>, opts: EncodeOptions, on_progress: Option<ProgressCallback>) -> Self {
        Self {
            opts,
            on_progress,
            dir: dir.into(),
            frames: 0,
            spec: None,
            output: None,
        }
    }
}

impl Encoder for FramesDirEncoder {
    fn start(&mut self, spec: &FrameSpec, output: &Path) -> Result<()> {
        validate(spec)?;
        std::fs::create_dir_all(&self.dir)?;
        self.spec = Some(spec.clone());
        self.output = Some(output.to_path_buf());
        self.frames = 0;
        Ok(())
    }

    fn write_frame(&mut self, bytes: &[u8]) -> Result<()> {
        if self.spec.is_none() {
            return Err(EncodeError::NotStarted);
        }
        let path = self.dir.join(format!("frame_{:06}.png", self.frames));
        std::fs::write(path, bytes)?;
        self.frames += 1;
        Ok(())
    }

    fn finish(self) -> Result<EncodeReport> {
        let spec = self.spec.ok_or(EncodeError::NotStarted)?;
        let output = self.output.ok_or(EncodeError::NotStarted)?;
        if self.frames == 0 {
            return Err(EncodeError::NoFrames);
        }
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let args = build_dir_args(&spec, &self.opts, &self.dir, &output);
        let mut child = spawn(&args)?;
        let stderr = child.stderr.take().ok_or(EncodeError::NotStarted)?;
        let drain = drain_stderr(stderr, self.on_progress.clone());

        let running = Running {
            child,
            drain,
            spec,
            output,
            frames: self.frames,
        };
        running.into_report(None)
    }
}
