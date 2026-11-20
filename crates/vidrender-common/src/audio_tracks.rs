//! Parse `<audio>` and `<video data-has-audio>` elements into audio tracks.
//!
//! Layer 2: data-start / data-end / data-duration / data-media-start /
//! data-playback-rate / loop / data-volume / data-fade-in / data-fade-out.
//! No FX or automation (layer 4). Uses a lightweight tag scan like
//! composition.rs (no HTML parser dependency).

use std::path::{Path, PathBuf};

use vidrender_core::AudioTrack;

/// Parse all audio-bearing elements in `html`, resolving relative `src` against
/// `base_dir`. Remote URLs are skipped with a warning.
pub fn parse_audio_tracks(html: &str, base_dir: &Path) -> Vec<AudioTrack> {
    let mut tracks = Vec::new();
    tracks.extend(scan_tags(html, base_dir, "audio"));
    tracks.extend(scan_video_tags(html, base_dir));
    tracks
}

/// Scan `<audio ...>` tags (all of them are audio tracks).
fn scan_tags(html: &str, base_dir: &Path, tag_name: &str) -> Vec<AudioTrack> {
    let mut tracks = Vec::new();
    let mut cursor = 0usize;
    let needle = format!("<{tag_name}");
    while let Some(rel) = html[cursor..].find(&needle) {
        let at = cursor + rel;
        let after = html.as_bytes().get(at + needle.len()).copied().unwrap_or(b' ');
        if !(after.is_ascii_whitespace() || after == b'>' || after == b'/') {
            cursor = at + needle.len();
            continue;
        }
        let Some(end) = html[at..].find('>').map(|e| at + e + 1) else { break };
        let tag = &html[at..end];
        cursor = end;
        if let Some(track) = build_track(tag, base_dir, false) {
            tracks.push(track);
        }
    }
    tracks
}

/// Scan `<video id data-has-audio="true" src=...>` tags (layer 2).
fn scan_video_tags(html: &str, base_dir: &Path) -> Vec<AudioTrack> {
    let mut tracks = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find("<video") {
        let at = cursor + rel;
        let after = html.as_bytes().get(at + 6).copied().unwrap_or(b' ');
        if !(after.is_ascii_whitespace() || after == b'>' || after == b'/') {
            cursor = at + 6;
            continue;
        }
        let Some(end) = html[at..].find('>').map(|e| at + e + 1) else { break };
        let tag = &html[at..end];
        cursor = end;
        // HY only treats videos with an id and data-has-audio="true" as tracks.
        if !attr(tag, "id").map(|v| !v.is_empty()).unwrap_or(false) {
            continue;
        }
        if attr(tag, "data-has-audio").as_deref() != Some("true") {
            continue;
        }
        if let Some(track) = build_track(tag, base_dir, true) {
            tracks.push(track);
        }
    }
    tracks
}

/// Build one AudioTrack from a tag slice, or None when src is missing/remote/unreadable.
fn build_track(tag: &str, base_dir: &Path, from_video: bool) -> Option<AudioTrack> {
    let src = attr(tag, "src")?;
    if src.starts_with("http://") || src.starts_with("https://")
        || src.starts_with("//") || src.starts_with("data:")
    {
        eprintln!("  audio `{src}` is remote; skipped");
        return None;
    }
    let path = base_dir.join(&src);
    if !path.is_file() {
        eprintln!("  audio `{src}` not found ({}); skipped", path.display());
        return None;
    }

    let start = attr_f64(tag, "data-start").unwrap_or(0.0).max(0.0);
    let end = attr_f64(tag, "data-end")
        .or_else(|| attr_f64(tag, "data-duration").map(|d| start + d))
        .unwrap_or(0.0);
    let media_start = attr_f64(tag, "data-media-start")
        .or_else(|| attr_f64(tag, "data-playback-start"))
        .unwrap_or(0.0)
        .max(0.0);
    let rate = attr_f64(tag, "data-playback-rate").unwrap_or(1.0);
    if rate < 0.5 || rate > 2.0 {
        eprintln!("  audio `{src}` playback-rate {rate} out of 0.5..2.0; clamped");
    }
    let volume = attr_f64(tag, "data-volume").unwrap_or(1.0).max(0.0);
    let fade_in = attr_f64(tag, "data-fade-in").unwrap_or(0.0).max(0.0);
    let fade_out = attr_f64(tag, "data-fade-out").unwrap_or(0.0).max(0.0);

    Some(AudioTrack {
        path,
        start,
        end,
        media_start,
        rate: rate.clamp(0.5, 2.0),
        looped: has_attr(tag, "loop"),
        volume,
        fade_in,
        fade_out,
        from_video,
    })
}

/// Find a quoted attribute value in a tag slice (case-insensitive name match).
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let name = name.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&name) {
        let at = cursor + rel;
        if at == 0 || bytes[at - 1].is_ascii_whitespace() {
            let rest = tag[at + name.len()..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                let mut chars = rest.chars();
                let quote = chars.next()?;
                if quote == '"' || quote == '\'' {
                    let body = &rest[quote.len_utf8()..];
                    return body.find(quote).map(|e| body[..e].to_string());
                }
            }
        }
        cursor = at + name.len();
    }
    None
}

fn attr_f64(tag: &str, name: &str) -> Option<f64> {
    let value = attr(tag, name)?;
    let v: f64 = value.trim().parse().ok()?;
    v.is_finite().then_some(v)
}

/// Whether a bare or valued attribute is present (e.g. `loop` / `loop="1"`).
fn has_attr(tag: &str, name: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let name = name.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&name) {
        let at = cursor + rel;
        if (at == 0 || bytes[at - 1].is_ascii_whitespace())
            && matches!(bytes.get(at + name.len()), Some(b' ' | b'>' | b'/' | b'='))
        {
            return true;
        }
        cursor = at + name.len();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_audio_element() {
        let html = r#"<html><body><audio id="bgm" src="audio/bgm.wav" autoplay loop></audio></body></html>"#;
        let dir = Path::new("C:/proj");
        // No real file needed for path shape assertion via a temp file below.
        let tracks = parse_audio_tracks(html, dir);
        // The file doesn't exist in tests, so it is skipped — assert that.
        assert!(tracks.is_empty());
    }

    #[test]
    fn parses_timing_and_rate() {
        let dir = std::env::temp_dir().join(format!("hf-audio-parse-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let wav = dir.join("bgm.wav");
        std::fs::write(&wav, b"fake").unwrap();
        let html = format!(
            r#"<audio src="bgm.wav" data-start="2" data-end="7" data-media-start="1.5" data-playback-rate="1.5" loop></audio>"#
        );
        let tracks = parse_audio_tracks(&html, &dir);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.start, 2.0);
        assert_eq!(t.end, 7.0);
        assert_eq!(t.media_start, 1.5);
        assert_eq!(t.rate, 1.5);
        assert!(t.looped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn data_duration_fallback_and_remote_skip() {
        let dir = std::env::temp_dir().join(format!("hf-audio-parse2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.wav"), b"x").unwrap();
        let html = r#"
          <audio src="a.wav" data-start="3" data-duration="4"></audio>
          <audio src="https://example.com/x.mp3"></audio>
          <audio src="missing.wav"></audio>
        "#;
        let tracks = parse_audio_tracks(html, &dir);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].start, 3.0);
        assert_eq!(tracks[0].end, 7.0);
        assert!(!tracks[0].looped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_volume_and_fades() {
        let dir = std::env::temp_dir().join(format!("hf-audio-parse3-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.wav"), b"x").unwrap();
        let html = r#"<audio src="a.wav" data-volume="0.5" data-fade-in="0.3" data-fade-out="0.7"></audio>"#;
        let tracks = parse_audio_tracks(html, &dir);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.volume, 0.5);
        assert_eq!(t.fade_in, 0.3);
        assert_eq!(t.fade_out, 0.7);
        assert!(!t.from_video);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_video_audio_tracks() {
        let dir = std::env::temp_dir().join(format!("hf-audio-parse4-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("v.mp4"), b"x").unwrap();
        let html = r#"
          <video id="v1" src="v.mp4" data-has-audio="true" data-start="1" data-duration="3"></video>
          <video id="v2" src="v.mp4"></video>
          <video src="v.mp4" data-has-audio="true"></video>
        "#;
        let tracks = parse_audio_tracks(html, &dir);
        // Only v1: has id + data-has-audio="true" + existing source.
        assert_eq!(tracks.len(), 1);
        assert!(tracks[0].from_video);
        assert_eq!(tracks[0].start, 1.0);
        assert_eq!(tracks[0].end, 4.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
