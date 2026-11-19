//! Render-mode video handling (upstream HyperFrames strategy).
//!
//! Browsers cannot reliably seek a paused `<video>` once per frame: the seek
//! keeps the media pipeline busy and can starve the page's paint loop. Upstream
//! solves this by decoding videos with FFmpeg before rendering and swapping a
//! sibling `<img>` per frame; the original `<video>` is hidden. We do the same
//! here, serving the extracted PNGs from the loopback static server.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// Timing of one `<video>` element, from its `data-*` attributes.
#[derive(Debug, Clone)]
struct VideoTiming {
    start: f64,
    duration: f64,
    media_start: f64,
    rate: f64,
    looped: bool,
}

impl Default for VideoTiming {
    fn default() -> Self {
        Self {
            start: 0.0,
            duration: f64::INFINITY,
            media_start: 0.0,
            rate: 1.0,
            looped: false,
        }
    }
}

/// One prepared video: where its frames live and how to map a composition
/// timestamp to a frame index.
#[derive(Debug, Clone)]
struct PreparedVideo {
    document_index: usize,
    timing: VideoTiming,
    base: String,
    count: usize,
    source_duration: f64,
}

/// Extracted frames for all local videos in a composition. Dropping this value
/// removes the temporary frames directory.
pub struct VideoFrames {
    dir: PathBuf,
    videos: Vec<PreparedVideo>,
    fps: f64,
}

impl Drop for VideoFrames {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl VideoFrames {
    /// How many video elements were converted. Zero means the composition has
    /// no local video and the page needs no injection.
    pub fn is_empty(&self) -> bool {
        self.videos.is_empty()
    }

    /// Script that installs hidden `<img>` siblings, hides the original
    /// videos, and records the frame tables on `window`.
    pub fn injection_script(&self) -> String {
        let entries: Vec<String> = self
            .videos
            .iter()
            .map(|video| {
                format!(
                    "{{ documentIndex:{document_index}, start:{start:?}, duration:{duration:?}, mediaStart:{media_start:?}, rate:{rate:?}, looped:{looped}, base:\"{base}\", count:{count}, fps:{fps}, sourceDuration:{source_duration:?} }}",
                    document_index = video.document_index,
                    fps = self.fps,
                    start = video.timing.start,
                    duration = video.timing.duration,
                    media_start = video.timing.media_start,
                    rate = video.timing.rate,
                    looped = video.timing.looped,
                    base = video.base,
                    count = video.count,
                    source_duration = video.source_duration,
                )
            })
            .collect();
        format!(
            r#"(function () {{
  var tables = [{entries}];
  window.__vidrenderFrames = [];
  var videos = Array.prototype.slice.call(document.querySelectorAll('video'));
  tables.forEach(function (table) {{
    var video = videos[table.documentIndex];
    if (!video) return;
    var img = document.createElement('img');
    img.setAttribute('data-vidrender-frame', String(table.documentIndex));
    // Keep the composition's timing contract so clip visibility also applies.
    ['data-start', 'data-duration', 'data-media-start', 'data-playback-rate', 'class'].forEach(function (name) {{
      if (video.hasAttribute(name)) img.setAttribute(name, video.getAttribute(name));
    }});
    img.style.cssText = video.style.cssText;
    var computed = window.getComputedStyle(video);
    ['position','left','right','top','bottom','width','height','objectFit','objectPosition',
     'transform','transformOrigin','opacity','zIndex','borderRadius','filter','clipPath',
     'mixBlendMode','maxWidth','maxHeight'].forEach(function (name) {{
      var value = computed.getPropertyValue(name);
      if (value) img.style.setProperty(name, value);
    }});
    img.style.display = 'block';
    img.style.visibility = 'visible';
    video.parentNode.insertBefore(img, video.nextSibling);
    // The clip visibility pass must not un-hide the original video; the img
    // sibling carries the same data-* timing and is the visible replacement.
    video.setAttribute('data-vidrender-original-video', '1');
    video.style.visibility = 'hidden';
    try {{ video.pause(); video.preload = 'none'; }} catch (e) {{}}
    table.img = img;
    window.__vidrenderFrames.push(table);
  }});
  return window.__vidrenderFrames.length;
}})()"#,
            entries = entries.join(",")
        )
    }
}

/// Extract video frames. `html_path` is the composition, `root` the directory
/// served by the loopback server. Missing/remote videos are skipped with a
/// warning rather than failing the whole render.
pub fn prepare(html_path: &Path, root: &Path, fps: f64) -> Result<VideoFrames> {
    let dir_name = format!(".vidrender-frames-{}", std::process::id());
    let dir = root.join(&dir_name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

    let html = std::fs::read_to_string(html_path)
        .with_context(|| format!("reading {}", html_path.display()))?;
    let mut videos = Vec::new();

    for (index, tag) in html_videos(&html).iter().enumerate() {
        let Some(src) = attr(tag, "src") else { continue };
        if src.contains("://") || src.starts_with("//") {
            eprintln!("  video `{src}` is remote; render-mode frame extraction skipped");
            continue;
        }
        let source = root.join(&src);
        if !source.is_file() {
            eprintln!("  video `{src}` not found; render-mode frame extraction skipped");
            continue;
        }

        let video_dir = dir.join(index.to_string());
        std::fs::create_dir_all(&video_dir)?;
        let status = {
            let _t = crate::profile::Timer::new("video ffmpeg extract(each)");
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-i",
                    &source.to_string_lossy(),
                    "-vf",
                    &format!("fps={fps}"),
                    "-start_number",
                    "0",
                    &video_dir.join("%05d.png").to_string_lossy(),
                ])
                .status()
                .with_context(|| format!("extracting frames from {}", source.display()))?
        };
        if !status.success() {
            eprintln!("  video `{src}` could not be decoded; leaving it untouched");
            continue;
        }
        let count = std::fs::read_dir(&video_dir)?.filter(|entry| {
            entry
                .as_ref()
                .map(|e| e.path().extension().and_then(|s| s.to_str()) == Some("png"))
                .unwrap_or(false)
        }).count();
        if count == 0 {
            continue;
        }
        let source_duration = probe_duration(&source).unwrap_or(count as f64 / fps);
        let timing = VideoTiming {
            start: attr(tag, "data-start").and_then(|s| s.parse().ok()).unwrap_or(0.0),
            duration: attr(tag, "data-duration")
                .and_then(|s| s.parse().ok())
                .unwrap_or(f64::INFINITY),
            media_start: attr(tag, "data-media-start")
                .or_else(|| attr(tag, "data-playback-start"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0),
            rate: attr(tag, "data-playback-rate")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1.0),
            looped: tag.contains(" loop"),
        };
        videos.push(PreparedVideo {
            document_index: index,
            timing,
            base: format!("/{dir_name}/{index}"),
            count,
            source_duration,
        });
    }

    // Only count videos we actually prepared; `videos` indexes into the
    // document's video list, so skipped videos leave a gap. The injection
    // script maps by ordinal, therefore compact the list and record the
    // original index in `base` instead.
    Ok(VideoFrames {
        dir,
        videos,
        fps,
    })
}

fn probe_duration(path: &Path) -> Option<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            &path.to_string_lossy(),
        ])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// Opening tags of `<video>` elements in a composition. The composition
/// contract is attribute driven, so a small scan is enough.
fn html_videos(html: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = html[cursor..].find("<video") {
        let start = cursor + rel;
        let Some(end) = html[start..].find('>') else { break };
        tags.push(html[start..start + end + 1].to_string());
        cursor = start + end + 1;
    }
    tags
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(name)?;
    let rest = tag[at + name.len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[quote.len_utf8()..];
    let end = body.find(quote)?;
    Some(body[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_video_tags_and_attributes() {
        let html = r#"<video src="a.mp4" data-start="1" data-media-start="2" loop muted></video>"#;
        let tags = html_videos(html);
        assert_eq!(tags.len(), 1);
        assert_eq!(attr(&tags[0], "src").as_deref(), Some("a.mp4"));
        assert_eq!(attr(&tags[0], "data-start").as_deref(), Some("1"));
        assert!(attr(&tags[0], "data-missing").is_none());
    }
}
