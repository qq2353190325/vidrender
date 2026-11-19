//! Backend-agnostic render options shared by the CLI and HTTP shells.
//!
//! The CLI builds these from flags, the HTTP shell from a JSON body. Both then
//! call `render_with` with a backend factory, so path/frame defaults live here
//! exactly once.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::{parse_frame_range, render, CaptureBackend, EncoderMode, RenderRequest};

/// User-facing parameters for one render, independent of the capture backend.
#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub duration: Option<f64>,
    /// Inclusive frame range string, e.g. `0-29`.
    pub frames: Option<String>,
    pub audio: Option<PathBuf>,
    pub crf: u8,
    pub encoder: EncoderMode,
    pub loop_audio: bool,
}

impl RenderOptions {
    /// Resolve the input path, the default output path, and the frame range.
    pub fn into_request(self) -> Result<RenderRequest> {
        let input = resolve_input(self.input)?;
        let output = self.output.unwrap_or_else(|| {
            input
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("out")
                .join(format!(
                    "{}.mp4",
                    input
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "out".into())
                ))
        });
        let frame_range = match &self.frames {
            Some(s) => Some(parse_frame_range(s)?),
            None => None,
        };
        Ok(RenderRequest {
            html_path: input,
            output,
            width: self.width,
            height: self.height,
            fps: self.fps,
            duration: self.duration,
            crf: self.crf,
            encoder: self.encoder,
            frame_range,
            audio: self.audio,
            loop_audio: self.loop_audio,
            on_progress: None,
        })
    }
}

fn resolve_input(path: PathBuf) -> Result<PathBuf> {
    if path.is_dir() {
        for name in ["index.html", "src/index.html", "composition.html"] {
            let candidate = path.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        bail!("no index.html found in {}", path.display());
    }
    if path.is_file() {
        return Ok(path);
    }
    bail!("{} does not exist", path.display())
}

/// Render with a caller-supplied capture backend.
pub fn render_with<B, F>(options: RenderOptions, make_backend: F) -> Result<PathBuf>
where
    B: CaptureBackend,
    F: FnOnce(u32, u32, f64) -> Result<B>,
{
    render(options.into_request()?, make_backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("examples")
            .join("hello")
            .join("index.html")
    }

    fn options(input: PathBuf) -> RenderOptions {
        RenderOptions {
            input,
            output: None,
            width: None,
            height: None,
            fps: None,
            duration: None,
            frames: None,
            audio: None,
            crf: 18,
            encoder: EncoderMode::Pipe,
            loop_audio: true,
        }
    }

    #[test]
    fn resolves_default_output_beside_input() {
        let input = fixture();
        let expected = input.parent().unwrap().join("out").join("index.mp4");
        let req = options(input.clone()).into_request().unwrap();
        assert_eq!(req.output, expected);
        assert_eq!(req.html_path, input);
    }

    #[test]
    fn parses_frame_range_into_request() {
        let mut opts = options(fixture());
        opts.frames = Some("0-29".into());
        let req = opts.into_request().unwrap();
        assert_eq!(req.frame_range, Some((0, 29)));
    }

    #[test]
    fn rejects_a_missing_input() {
        assert!(options(PathBuf::from("no-such-composition.html"))
            .into_request()
            .is_err());
    }
}
