//! Composition parsing + CLI override resolution (大内核.MD §7).
//!
//! Parse through the small kernel's contract scanner, then apply the priority
//! CLI explicit > composition data-* > built-in default.

use std::path::Path;

use vidrender_core::FrameSpec;

use crate::CompositionSource;

/// Effective render plan shared with the pipeline.
#[derive(Debug, Clone)]
pub struct RenderPlan {
    pub source: CompositionSource,
    pub spec: FrameSpec,
    pub frames: u32,
}

/// Resolve a composition file into a concrete render plan.
///
/// The composition's `data-width/height/duration` come from `vidrender-core`;
/// `fps` has no data-* in the core scanner, so it is always CLI/default.
pub fn resolve_composition(
    html_path: &Path,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    duration: Option<f64>,
) -> anyhow::Result<CompositionSource> {
    let html = std::fs::read_to_string(html_path)
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", html_path.display()))?;
    // The system-WebView contract uses the unprefixed data-* attributes
    // (data-composition-id / data-width / data-height / data-duration), which
    // hf-core parses. The small kernel's data-hf-* scanner targets a different
    // producer convention and is not used here.
    let info = hf_core::parse(&html)
        .map_err(|e| anyhow::anyhow!("parsing composition {}: {e}", html_path.display()))?;

    let w = width.or(Some(info.width)).unwrap_or(1920);
    let h = height.or(Some(info.height)).unwrap_or(1080);
    let f = fps.unwrap_or(hf_core::Composition::DEFAULT_FPS);
    let d = duration.or(Some(info.duration)).unwrap_or(0.0);

    if d <= 0.0 {
        anyhow::bail!(
            "composition has no data-duration and no --duration was given; frame count is unknown"
        );
    }
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        anyhow::bail!("width/height must be positive even numbers (got {w}x{h})");
    }

    Ok(CompositionSource {
        html_path: html_path.to_path_buf(),
        width: w,
        height: h,
        fps: f,
        duration: d,
    })
}

/// Build the frame plan: N = round(duration * fps).
pub fn frame_count(source: &CompositionSource) -> u32 {
    (source.duration * source.fps).round().max(1.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_the_hello_fixture_without_overrides() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("examples")
            .join("hello")
            .join("index.html");
        let source = resolve_composition(&path, None, None, None, None)
            .expect("hello fixture must parse without CLI overrides");
        assert_eq!(source.width, 1280);
        assert_eq!(source.height, 720);
        assert_eq!(source.duration, 3.0);
        assert_eq!(frame_count(&source), 90);
    }

    #[test]
    fn frame_count_rounds_duration_times_fps() {
        let source = CompositionSource {
            html_path: PathBuf::from("x.html"),
            width: 1920,
            height: 1080,
            fps: 30.0,
            duration: 3.0,
        };
        assert_eq!(frame_count(&source), 90);
    }
}
