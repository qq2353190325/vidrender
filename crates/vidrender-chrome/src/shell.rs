//! Chrome headless-shell acquisition. The Rust binary never contains the
//! browser itself: a build may be bundled beside the executable in a release
//! zip, cached on disk, installed system-wide, or downloaded on demand.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

/// Pinned build, matching the cache layout the big kernel's CDP client reads.
pub const PINNED_VERSION: &str = "152.0.7977.30";

/// Cache root used by `@puppeteer/browsers --path`, identical to the directory
/// the CDP client scans (`~/.cache/vidrender/chrome/chrome-headless-shell`).
pub fn cache_root() -> Result<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .context("no home directory to host the browser cache")?;
    Ok(Path::new(&home)
        .join(".cache")
        .join("vidrender")
        .join("chrome")
        .join("chrome-headless-shell"))
}

/// Return an installed browser path, downloading the pinned build if needed.
///
/// The download is delegated to `@puppeteer/browsers`, the same installer
/// HyperFrames uses; it needs `npx` on PATH and network access on first run.
pub fn ensure_browser() -> Result<PathBuf> {
    if let Ok(path) = crate::cdp::browser_path() {
        return Ok(path);
    }

    let cache = cache_root()?;
    std::fs::create_dir_all(&cache)
        .with_context(|| format!("creating {}", cache.display()))?;
    let spec = format!("chrome-headless-shell@{PINNED_VERSION}");
    eprintln!(
        "no headless browser found; set VIDRENDER_BROWSER_PATH or use the Chrome-bundled \
         package to avoid downloading. Downloading automatically now."
    );
    eprintln!("browser not found; downloading {spec} into {}", cache.display());
    let status = Command::new("npx")
        .args([
            "--yes",
            "@puppeteer/browsers",
            "install",
            &spec,
            "--path",
            &cache.to_string_lossy(),
        ])
        .status()
        .context("running npx @puppeteer/browsers install")?;
    if !status.success() {
        bail!("failed to install {spec}; check network access and npx");
    }
    crate::cdp::browser_path().context("browser still not found after download")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_version_is_a_full_build_number() {
        assert_eq!(PINNED_VERSION.split('.').count(), 4);
    }
}
