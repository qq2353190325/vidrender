//! Frame types and hard validation (小内核.MD §3/§4).

use std::path::PathBuf;

use serde::Serialize;

use crate::{EncodeError, Result};

/// Raw video vs a stream of encoded PNG/JPEG frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFormat {
    RawVideo,
    Image2Pipe,
    /// image2pipe fed with JPEG frames (explicit -vcodec mjpeg; autodetect
    /// cannot classify very small flat JPEGs).
    Image2PipeJpeg,
}

/// Pixel byte order. macOS CGImage is typically BGRA; feeding the wrong one swaps red/blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixFmt {
    Bgra,
    Rgba,
}

impl PixFmt {
    pub fn as_str(self) -> &'static str {
        match self {
            PixFmt::Bgra => "bgra",
            PixFmt::Rgba => "rgba",
        }
    }
}

impl std::str::FromStr for PixFmt {
    type Err = EncodeError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "bgra" => Ok(PixFmt::Bgra),
            "rgba" => Ok(PixFmt::Rgba),
            other => Err(EncodeError::InvalidSpec(format!(
                "unknown pix-fmt `{other}`, expected bgra|rgba"
            ))),
        }
    }
}

/// Settings that affect the picture but are not part of the frame stream itself.
#[derive(Debug, Clone)]
pub struct EncodeOptions {
    /// x264 constant rate factor (lower is better and bigger).
    pub crf: u8,
    /// Optional output normalization when frame size != target size (Retina).
    pub scale: Option<(u32, u32)>,
    /// Optional audio file muxed into the output (M4). ffmpeg reads the path
    /// directly as a second input; the video still arrives on stdin.
    pub audio: Option<PathBuf>,
    /// Loop the audio to fill the whole video (BGM shorter than the film).
    /// Used as `-stream_loop -1` on the audio input.
    pub loop_audio: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            crf: 18,
            scale: None,
            audio: None,
            loop_audio: true,
        }
    }
}

/// The frame contract. Frame stream size is fixed by width * height * 4 in raw mode.
#[derive(Debug, Clone)]
pub struct FrameSpec {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub pix_fmt: PixFmt,
    pub input_format: InputFormat,
}

/// Result of a completed encode.
#[derive(Debug, Clone)]
pub struct EncodeReport {
    pub path: PathBuf,
    pub frames_written: u64,
    pub duration_secs: f64,
    pub ffmpeg_exit: i32,
}

/// A progress event emitted while ffmpeg drains its stderr.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum ProgressEvent {
    Progress { frame: u64, time: f64 },
}

/// Hard validation (小内核.MD §4): libx264 + yuv420p needs even dimensions,
/// and fps is clamped to a sane range. Errors are surfaced, never silently clamped.
pub fn validate(spec: &FrameSpec) -> Result<()> {
    if spec.width == 0 || spec.height == 0 {
        return Err(EncodeError::InvalidSpec(
            "width and height must be > 0".into(),
        ));
    }
    if spec.width % 2 != 0 || spec.height % 2 != 0 {
        return Err(EncodeError::InvalidSpec(format!(
            "width and height must be even for yuv420p (got {}x{})",
            spec.width, spec.height
        )));
    }
    if !spec.fps.is_finite() || spec.fps < 1.0 || spec.fps > 120.0 {
        return Err(EncodeError::InvalidSpec(format!(
            "fps must be in [1, 120] (got {})",
            spec.fps
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(w: u32, h: u32, fps: f64) -> FrameSpec {
        FrameSpec {
            width: w,
            height: h,
            fps,
            pix_fmt: PixFmt::Bgra,
            input_format: InputFormat::RawVideo,
        }
    }

    #[test]
    fn accepts_valid_spec() {
        assert!(validate(&spec(1920, 1080, 30.0)).is_ok());
    }

    #[test]
    fn rejects_odd_dimensions() {
        assert!(validate(&spec(1921, 1080, 30.0)).is_err());
        assert!(validate(&spec(1920, 1081, 30.0)).is_err());
    }

    #[test]
    fn rejects_fps_out_of_range() {
        assert!(validate(&spec(1920, 1080, 0.5)).is_err());
        assert!(validate(&spec(1920, 1080, 121.0)).is_err());
        assert!(validate(&spec(1920, 1080, f64::NAN)).is_err());
    }

    #[test]
    fn parses_pix_fmt_case_insensitively() {
        assert_eq!("BGRA".parse::<PixFmt>().unwrap(), PixFmt::Bgra);
        assert_eq!("rgba".parse::<PixFmt>().unwrap(), PixFmt::Rgba);
        assert!("rgb".parse::<PixFmt>().is_err());
    }

    #[test]
    fn progress_event_serializes_to_json() {
        let ev = ProgressEvent::Progress {
            frame: 123,
            time: 4.1,
        };
        assert_eq!(
            serde_json::to_string(&ev).unwrap(),
            r#"{"event":"progress","frame":123,"time":4.1}"#
        );
    }
}
