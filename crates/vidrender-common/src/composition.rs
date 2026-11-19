//! Composition parsing + CLI override resolution (大内核.MD §7).
//!
//! Parse the composition's `data-*` contract with the local scanner, then apply
//! the priority CLI explicit > composition data-* > built-in default.

use std::path::Path;

use vidrender_core::FrameSpec;

use crate::CompositionSource;

/// Minimal contract scanner, folded in from the old `hf-core` crate. The
/// composition contract is a handful of `data-*` attributes on one root, so a
/// dependency-free scan is enough and keeps the kernel count small.
mod contract {
    #[derive(Debug, Clone, PartialEq)]
    pub struct Composition {
        pub id: String,
        pub width: u32,
        pub height: u32,
        pub duration: f64,
        pub start: f64,
    }

    impl Composition {
        pub const DEFAULT_FPS: f64 = 30.0;
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum ParseError {
        NoRoot,
        Missing(&'static str),
    }

    impl std::fmt::Display for ParseError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::NoRoot => write!(f, "no element with data-composition-id found"),
                Self::Missing(attr) => write!(f, "composition root is missing a valid {attr}"),
            }
        }
    }

    pub fn parse(html: &str) -> Result<Composition, ParseError> {
        let tag = find_root_tag(html).ok_or(ParseError::NoRoot)?;
        let id = attr(&tag, "data-composition-id").unwrap_or_else(|| "main".to_string());

        // Defaults mirror HyperFrames' compiler (htmlCompiler.ts:2483): a missing
        // data-width/height is portrait 1080x1920, and duration accepts either
        // `data-duration` or the `data-composition-duration` alias. True values on
        // the root always win; `data-resolution` on <html> is a landscape/portrait
        // hint (see types.ts CANVAS_DIMENSIONS) for compositions that declare only
        // the preset, as ShadowMill projects do.
        // The resolution preset lives on <html>, not the composition root.
        let html_tag = html
            .find("<html")
            .and_then(|at| html[at..].find('>').map(|end| &html[at..at + end + 1]))
            .unwrap_or("");
        let resolution = attr(html_tag, "data-resolution").unwrap_or_default();
        // ShadowMill puts data-composition-duration on <html>, HyperFrames on the
        // [data-composition-id] root. Accept both locations.
        let html_duration = attr_f64(html_tag, "data-composition-duration");
        let (rw, rh) = match resolution.as_str() {
            "landscape" => (1920, 1080),
            "portrait" => (1080, 1920),
            _ => (1080, 1920),
        };
        let width = attr_u32(&tag, "data-width").unwrap_or(rw);
        let height = attr_u32(&tag, "data-height").unwrap_or(rh);
        let duration = attr_f64(&tag, "data-duration")
            .or_else(|| attr_f64(&tag, "data-composition-duration"))
            .or(html_duration)
            .unwrap_or(0.0);
        let start = attr_f64(&tag, "data-start").unwrap_or(0.0);
        Ok(Composition { id, width, height, duration, start })
    }

    fn find_root_tag(html: &str) -> Option<String> {
        let mut fallback: Option<String> = None;
        let mut cursor = 0usize;
        while let Some(rel) = html[cursor..].find("data-composition-id") {
            let at = cursor + rel;
            let open = html[..at].rfind('<')?;
            let close = html[at..].find('>')? + at;
            let tag = &html[open..=close];
            match attr(tag, "data-composition-id").as_deref() {
                Some("main") => return Some(tag.to_string()),
                Some(_) if fallback.is_none() => fallback = Some(tag.to_string()),
                _ => {}
            }
            cursor = close;
        }
        fallback
    }

    fn attr(tag: &str, name: &str) -> Option<String> {
        let bytes = tag.as_bytes();
        let mut cursor = 0usize;
        while let Some(rel) = tag[cursor..].find(name) {
            let at = cursor + rel;
            if at == 0 || bytes[at - 1].is_ascii_whitespace() {
                let rest = tag[at + name.len()..].trim_start();
                if let Some(value) = rest.strip_prefix('=') {
                    let value = value.trim_start();
                    let mut chars = value.chars();
                    let quote = chars.next()?;
                    if quote == '"' || quote == '\'' {
                        let body = &value[1..];
                        return body.find(quote).map(|end| body[..end].to_string());
                    }
                }
            }
            cursor = at + name.len();
        }
        None
    }

    fn attr_u32(tag: &str, name: &str) -> Option<u32> {
        attr(tag, name)?.trim().parse().ok()
    }

    fn attr_f64(tag: &str, name: &str) -> Option<f64> {
        let parsed: f64 = attr(tag, name)?.trim().parse().ok()?;
        parsed.is_finite().then_some(parsed)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_the_documented_root() {
            let doc = r#"<div data-composition-id="main" data-width="1920" data-height="1080" data-duration="10"></div>"#;
            let c = parse(doc).unwrap();
            assert_eq!((c.width, c.height, c.duration), (1920, 1080, 10.0));
        }

        #[test]
        fn prefers_main_and_rejects_bad_roots() {
            let doc = "<div data-composition-id='scene' data-width='8' data-height='8' data-duration='1'></div>\
                       <div data-composition-id='main' data-width='1920' data-height='1080' data-duration='10'></div>";
            assert_eq!(parse(doc).unwrap().width, 1920);
            assert_eq!(parse("<html></html>").unwrap_err(), ParseError::NoRoot);
        }

        #[test]
        fn defaults_to_hy_portrait_without_any_data_attributes() {
            let c = parse(r#"<div data-composition-id="main"></div>"#).unwrap();
            assert_eq!((c.width, c.height, c.duration), (1080, 1920, 0.0));
        }

        #[test]
        fn data_resolution_landscape_sets_1920x1080() {
            let doc = r#"<html data-resolution="landscape"><div data-composition-id="main"
                           data-composition-duration="45"></div></html>"#;
            let c = parse(doc).unwrap();
            assert_eq!((c.width, c.height, c.duration), (1920, 1080, 45.0));
        }

        #[test]
        fn reads_duration_from_html_tag_shadowmill_style() {
            let doc = r#"<html lang="zh-CN" data-resolution="landscape" data-composition-duration="45">
                           <div id="main" data-composition-id="main"></div></html>"#;
            let c = parse(doc).unwrap();
            assert_eq!((c.width, c.height, c.duration), (1920, 1080, 45.0));
        }

        #[test]
        fn root_dimensions_override_resolution_hint() {
            let doc = r#"<html data-resolution="landscape"><div data-composition-id="main"
                           data-width="1280" data-height="720" data-duration="3"></div></html>"#;
            let c = parse(doc).unwrap();
            assert_eq!((c.width, c.height, c.duration), (1280, 720, 3.0));
        }
    }
}

/// Effective render plan shared with the pipeline.
#[derive(Debug, Clone)]
pub struct RenderPlan {
    pub source: CompositionSource,
    pub spec: FrameSpec,
    pub frames: u32,
}

/// Resolve a composition file into a concrete render plan.
///
/// The composition's `data-width/height/duration` come from the local scanner;
/// `fps` has no data-* attribute, so it is always CLI/default.
pub fn resolve_composition(
    html_path: &Path,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    duration: Option<f64>,
) -> anyhow::Result<CompositionSource> {
    let html = std::fs::read_to_string(html_path)
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", html_path.display()))?;
    // The render contract uses unprefixed data-* attributes on the root. The
    // small kernel's data-hf-* scanner targets a different producer convention
    // and is not used here.
    let info = contract::parse(&html)
        .map_err(|e| anyhow::anyhow!("parsing composition {}: {e}", html_path.display()))?;

    let w = width.or(Some(info.width)).unwrap_or(1920);
    let h = height.or(Some(info.height)).unwrap_or(1080);
    let f = fps.unwrap_or(contract::Composition::DEFAULT_FPS);
    let d = duration.or(Some(info.duration)).unwrap_or(0.0);
    // Explicit static span (M3): no screenshot inside [start, end).
    let static_span = match (
        declared_seconds(&html, "data-static-start"),
        declared_seconds(&html, "data-static-end"),
    ) {
        (Some(start), Some(end)) if end > start => Some((start, end)),
        _ => None,
    };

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
        static_span,
    })
}

/// Read one quoted numeric `data-*` attribute from an HTML document. The
/// composition contract is a handful of attributes, so a scan avoids pulling
/// an HTML parser into the binary.
fn declared_seconds(html: &str, name: &str) -> Option<f64> {
    let at = html.find(name)?;
    let rest = html[at + name.len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[quote.len_utf8()..];
    let end = body.find(quote)?;
    body[..end]
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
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
            static_span: None,
        };
        assert_eq!(frame_count(&source), 90);
    }

    #[test]
    fn reads_explicit_static_span() {
        let html = r#"<div data-composition-id="main" data-static-start="1" data-static-end="2.5"></div>"#;
        assert_eq!(declared_seconds(html, "data-static-start"), Some(1.0));
        assert_eq!(declared_seconds(html, "data-static-end"), Some(2.5));
        assert_eq!(declared_seconds(html, "data-missing"), None);
    }
}
