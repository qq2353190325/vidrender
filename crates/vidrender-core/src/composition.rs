//! Minimal HTML metadata extraction (小内核.MD §8).
//!
//! Reads `data-hf-duration` / `data-hf-fps` / `data-hf-width` / `data-hf-height`
//! with a string scan — no full HTML AST dependency. Returns partial metadata;
//! the consumer decides the fallback (CLI args or built-in defaults).

/// Partial composition metadata. `None` means "not declared".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompositionInfo {
    pub duration: Option<f64>,
    pub fps: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Scan an HTML string for the declared `data-hf-*` attributes.
pub fn parse(html: &str) -> CompositionInfo {
    CompositionInfo {
        duration: attr_f64(html, "data-hf-duration"),
        fps: attr_f64(html, "data-hf-fps"),
        width: attr_u32(html, "data-hf-width"),
        height: attr_u32(html, "data-hf-height"),
    }
}

/// Find a `name="value"` or `name='value'` pair, case-insensitively.
fn attr_value(html: &str, name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(&needle) {
        let at = from + rel;
        let after = at + needle.len();
        let rest = &html[after..];
        if let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('"') {
                if let Some(end) = rest.find('"') {
                    return Some(rest[..end].to_string());
                }
            } else if let Some(rest) = rest.strip_prefix('\'') {
                if let Some(end) = rest.find('\'') {
                    return Some(rest[..end].to_string());
                }
            }
        }
        from = after;
    }
    None
}

fn attr_f64(html: &str, name: &str) -> Option<f64> {
    attr_value(html, name)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn attr_u32(html: &str, name: &str) -> Option<u32> {
    attr_value(html, name).and_then(|s| s.parse::<u32>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_declared_metadata() {
        let html = r#"<html data-hf-duration="3" data-hf-fps="30"
                         data-hf-width="1920" data-hf-height="1080">
                         <div data-composition-id="main"></div></html>"#;
        assert_eq!(
            parse(html),
            CompositionInfo {
                duration: Some(3.0),
                fps: Some(30.0),
                width: Some(1920),
                height: Some(1080),
            }
        );
    }

    #[test]
    fn missing_attributes_are_none() {
        let info = parse("<div data-composition-id='main'></div>");
        assert_eq!(info, CompositionInfo::default());
    }

    #[test]
    fn tolerates_single_quotes_and_case() {
        let info = parse("<html DATA-HF-DURATION='4.5' data-hf-width='640'>");
        assert_eq!(info.duration, Some(4.5));
        assert_eq!(info.width, Some(640));
        assert_eq!(info.height, None);
    }
}
