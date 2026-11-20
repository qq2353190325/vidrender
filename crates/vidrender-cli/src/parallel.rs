//! Process-level parallel rendering (M4).
//!
//! Split a composition's frame range into N contiguous segments, spawn N
//! child `vidrender` processes (each running the normal single-render path),
//! then concat their MP4 outputs losslessly with `-c copy`. Audio is muxed
//! once at the end so segments stay video-only (avoids repeated AAC encodes
//! and priming-sample gaps at segment boundaries).
//!
//! Design rationale and measured speedups: see `M4-并行化设计.MD`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use vidrender_common::{frame_count, resolve_composition};

/// Environment flag set on worker processes to prevent recursive parallelization.
pub const WORKER_ENV: &str = "VIDRENDER_WORKER";

/// Maximum workers for an explicit `--jobs N` request.
const HARD_MAX_WORKERS: usize = 8;
/// Auto-sizing ceiling: measured 8 workers already regressed on 24 cores.
const AUTO_MAX_WORKERS: usize = 6;
/// Logical cores per worker for the CPU constraint (our workers are lighter
/// than HyperFrames' full-Chrome workers, hence /6 vs their /8).
const CORES_PER_WORKER: usize = 6;
/// Minimum frames per worker. Measured: 150 frames/worker showed no speedup
/// (0.99x), 300 frames/worker gave 1.52x, 337 gave 1.90x. 250 is the
/// conservative floor: below it a worker's startup cost (composition parse,
/// video extraction, browser launch) isn't amortized.
const MIN_FRAMES_PER_WORKER: u32 = 250;

/// Resolve `--jobs`: 0 = auto, explicit N is clamped then frame-capped.
/// Returns (workers, bound_by) for logging. The frame floor applies even to
/// explicit requests — below it, extra workers make the render slower.
pub fn resolve_jobs(requested: usize, total_frames: u32) -> (usize, &'static str) {
    // Hard frame floor: never start a worker with fewer than MIN_FRAMES_PER_WORKER.
    let frame_cap = ((total_frames / MIN_FRAMES_PER_WORKER) as usize).max(1);

    if requested > 0 {
        let wanted = requested.clamp(1, HARD_MAX_WORKERS);
        let workers = wanted.min(frame_cap);
        let bound = if workers < wanted { "frames" } else { "explicit" };
        return (workers, bound);
    }

    // Auto: min of cpu / frames / ceiling, floored at 1.
    let cpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let cpu_based = (cpu / CORES_PER_WORKER).clamp(1, AUTO_MAX_WORKERS);

    let workers = cpu_based.min(frame_cap);
    let bound_by = if workers == cpu_based { "cpu" } else { "frames" };
    (workers, bound_by)
}

/// One contiguous frame segment `[start, end]` (inclusive, 0-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub start: u32,
    pub end: u32,
}

/// Split `[0, total_frames)` into `workers` contiguous segments. Each worker
/// gets at least `MIN_FRAMES_PER_WORKER` frames when possible; workers beyond
/// `total_frames / MIN_FRAMES_PER_WORKER` are omitted.
pub fn split_frames(total_frames: u32, workers: usize) -> Vec<Segment> {
    if total_frames == 0 || workers == 0 {
        return Vec::new();
    }
    // Floor, matching resolve_jobs' frame_cap: never create a segment with
    // fewer than MIN_FRAMES_PER_WORKER frames just to use another worker.
    let max_workers = (total_frames / MIN_FRAMES_PER_WORKER) as usize;
    let workers = workers.min(max_workers.max(1));
    let per = (total_frames as usize + workers - 1) / workers; // ceil
    let mut segments = Vec::with_capacity(workers);
    for i in 0..workers {
        let start = (i * per) as u32;
        if start >= total_frames {
            break;
        }
        let end = ((i + 1) * per - 1).min(total_frames as usize - 1) as u32;
        segments.push(Segment { start, end });
    }
    segments
}

/// Resolve the composition HTML path (directory → index.html) and total frames.
pub fn total_frames(input: &Path, width: Option<u32>, height: Option<u32>, fps: Option<f64>, duration: Option<f64>) -> Result<u32> {
    let html = resolve_input(input)?;
    let source = resolve_composition(&html, width, height, fps, duration)
        .with_context(|| format!("resolving composition {}", html.display()))?;
    Ok(frame_count(&source))
}

fn resolve_input(path: &Path) -> Result<PathBuf> {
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
        return Ok(path.to_path_buf());
    }
    bail!("{} does not exist", path.display())
}

/// Parameters a worker process needs, forwarded from the parent CLI.
#[derive(Clone, Debug)]
pub struct ParallelJob<'a> {
    pub input: &'a str,
    /// Composition HTML path, used to parse <audio> tracks for the single
    /// post-concat audio mix (workers render video only).
    pub composition: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub duration: Option<f64>,
    pub crf: u8,
    pub encoder: &'a str,
    pub backend: &'a str,
    pub chrome_mode: &'a str,
}

/// Run a render in parallel across `segments`: spawn one child process per
/// segment (video-only), concat the parts with `-c copy`, then mux audio once.
/// Returns the final output path.
pub fn render_parallel(job: &ParallelJob, segments: &[Segment], final_output: &Path) -> Result<PathBuf> {
    if segments.is_empty() {
        bail!("no frames to render");
    }

    let exe = std::env::current_exe().context("finding current executable")?;
    let work_dir = temp_dir_for(final_output);
    std::fs::create_dir_all(&work_dir)
        .with_context(|| format!("creating {}", work_dir.display()))?;

    let result = (|| -> Result<()> {
        // 1. Spawn one worker per segment. Each worker's stderr is piped so the
        // parent can aggregate per-worker frame counts into ONE global progress
        // line (mirrors HyperFrames' workerProgress Map in parallelCoordinator.ts).
        // Raw inherit would leak N interleaved `frame k/M` lines (M = segment
        // length, e.g. 338) and the UI would show a jumping "338/338".
        let total_frames = segments.last().map(|s| s.end + 1).unwrap_or(0);
        let progress: Arc<Mutex<Vec<u32>>> =
            Arc::new(Mutex::new(vec![0; segments.len()]));
        let stop = Arc::new(Mutex::new(false));

        let mut children = Vec::new();
        for (i, seg) in segments.iter().enumerate() {
            let part = work_dir.join(format!("part_{i:04}.mp4"));
            let mut cmd = Command::new(&exe);
            cmd.arg("render")
                .arg(job.input)
                .args(["--frames", &format!("{}-{}", seg.start, seg.end)])
                .args(["--output", &part.to_string_lossy()])
                .args(["--crf", &job.crf.to_string()])
                .args(["--encoder", job.encoder])
                .args(["--backend", job.backend])
                .args(["--chrome-mode", job.chrome_mode])
                .args(["--json=false"])
                // Workers never see audio: it is muxed once after concat.
                .env(WORKER_ENV, "1")
                .stdin(Stdio::null())
                .stderr(Stdio::piped());
            if let Some(w) = job.width { cmd.args(["--width", &w.to_string()]); }
            if let Some(h) = job.height { cmd.args(["--height", &h.to_string()]); }
            if let Some(f) = job.fps { cmd.args(["--fps", &f.to_string()]); }
            if let Some(d) = job.duration { cmd.args(["--duration", &d.to_string()]); }
            eprintln!("  worker {}/{}: frames {}-{}", i + 1, segments.len(), seg.start, seg.end);
            let mut child = cmd.spawn().with_context(|| format!("spawning worker {i}"))?;
            let stderr = child.stderr.take().context("worker stderr not piped")?;
            let progress = Arc::clone(&progress);
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    // The pipeline prints `  frame N/M` every 15 frames; N is
                    // 1-based within the segment. Map to a global frame index.
                    if let Some((n, m)) = parse_frame_line(&line) {
                        // Store this worker's SEGMENT-local frame count. The
                        // parent sums the per-worker counts to get the global
                        // done count (summing global frame numbers would
                        // triple-count the segment offsets).
                        let local = n.min(m);
                        if let Ok(mut p) = progress.lock() {
                            p[i] = p[i].max(local);
                        }
                    } else {
                        // Non-progress lines (errors/warnings) go straight to
                        // the parent's stderr so diagnostics are not lost.
                        eprintln!("{line}");
                    }
                }
            });
            children.push(child);
        }

        // 2. Aggregator thread: print ONE global `frame N/total` line as workers
        // advance, so the product UI sees a single monotonic progress stream.
        {
            let progress = Arc::clone(&progress);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut last = 0u32;
                while !*stop.lock().unwrap_or_else(|e| e.into_inner()) {
                    let done: u32 = progress
                        .lock()
                        .map(|p| p.iter().sum())
                        .unwrap_or(0);
                    if done > last {
                        eprintln!("  frame {done}/{total_frames}");
                        last = done;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            });
        }

        // 3. Wait for all workers; bail on any failure.
        for (i, child) in children.iter_mut().enumerate() {
            let status = child.wait().with_context(|| format!("waiting for worker {i}"))?;
            if !status.success() {
                *stop.lock().unwrap_or_else(|e| e.into_inner()) = true;
                bail!("worker {i} failed with {status}");
            }
        }
        *stop.lock().unwrap_or_else(|e| e.into_inner()) = true;

        // 3. Concat video-only parts losslessly.
        let mut parts = Vec::new();
        for i in 0..segments.len() {
            parts.push(work_dir.join(format!("part_{i:04}.mp4")));
        }
        for (i, part) in parts.iter().enumerate() {
            if !part.is_file() {
                bail!("worker {i} produced no output at {}", part.display());
            }
        }

        let concat_list = work_dir.join("concat.txt");
        let list_text = parts
            .iter()
            .map(|p| format!("file '{}'", slash_path(p)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&concat_list, list_text.as_bytes())
            .with_context(|| format!("writing {}", concat_list.display()))?;

        // 4. Parse <audio> tracks from the composition. Workers rendered video
        // only, so we mix the full soundtrack ONCE here and mux it after concat.
        let html = std::fs::read_to_string(&job.composition)
            .with_context(|| format!("reading {} for audio tracks", job.composition.display()))?;
        let base = job.composition.parent().unwrap_or_else(|| Path::new("."));
        let tracks = vidrender_common::parse_audio_tracks(&html, base);
        let has_audio = !tracks.is_empty();

        // Video concat: into a temp file when audio must be muxed afterwards.
        let silent = if has_audio {
            work_dir.join("silent.mp4")
        } else {
            final_output.to_path_buf()
        };
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
            .arg(&concat_list)
            .args(["-c", "copy"])
            .arg(&silent)
            .stderr(Stdio::inherit())
            .status()
            .context("running ffmpeg concat")?;
        if !status.success() {
            bail!("ffmpeg concat failed");
        }

        if has_audio {
            let film_duration = segments.last().map(|s| (s.end + 1) as f64)
                .unwrap_or(0.0) / job.fps.unwrap_or(30.0);
            // a) mix tracks into a standalone AAC (multi-track amix graph).
            let mixed = work_dir.join("mixed.m4a");
            let mix_args = vidrender_core::build_audio_mix_args(&tracks, film_duration, &mixed);
            let status = Command::new("ffmpeg")
                .args(&mix_args)
                .stderr(Stdio::inherit())
                .status()
                .context("running ffmpeg audio mix")?;
            if !status.success() {
                bail!("ffmpeg audio mix failed");
            }
            // b) mux the mixed audio with the silent video (stream copy video).
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-i"])
                .arg(&silent)
                .args(["-i"])
                .arg(&mixed)
                .args(["-c:v", "copy", "-c:a", "aac", "-shortest"])
                .arg(final_output)
                .stderr(Stdio::inherit())
                .status()
                .context("running ffmpeg audio mux")?;
            if !status.success() {
                bail!("ffmpeg audio mux failed");
            }
        }
        Ok(())
    })();

    if result.is_err() {
        eprintln!("parallel: temporary files kept at {} for diagnosis", work_dir.display());
    } else {
        let _ = std::fs::remove_dir_all(&work_dir);
    }
    result?;
    Ok(final_output.to_path_buf())
}

fn temp_dir_for(output: &Path) -> PathBuf {
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    // Canonicalize the parent so every path we hand to child processes and
    // ffmpeg is absolute — relative paths can resolve differently once a
    // child changes its working directory.
    let parent = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(".vidrender-parallel-{stamp}"))
}

/// Windows paths in ffmpeg concat lists must use forward slashes.
fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Parse the pipeline's `  frame N/M` progress line. N is 1-based within a
/// segment; returns (N, M) so the parent can map N to a global frame index.
fn parse_frame_line(line: &str) -> Option<(u32, u32)> {
    let rest = line.trim().strip_prefix("frame ")?;
    let (n, m) = rest.split_once('/')?;
    Some((n.trim().parse().ok()?, m.trim().parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pipeline_frame_lines() {
        assert_eq!(parse_frame_line("  frame 15/338"), Some((15, 338)));
        assert_eq!(parse_frame_line("  frame 338/338"), Some((338, 338)));
        assert_eq!(parse_frame_line("  frame 1/90"), Some((1, 90)));
        // Non-progress lines must not be mistaken for progress.
        assert_eq!(parse_frame_line("  worker 1/4: frames 0-337"), None);
        assert_eq!(parse_frame_line("error: something failed"), None);
    }

    #[test]
    fn splits_evenly() {
        assert_eq!(
            split_frames(600, 2),
            vec![Segment { start: 0, end: 299 }, Segment { start: 300, end: 599 }]
        );
    }

    #[test]
    fn last_segment_takes_remainder() {
        // 800 frames / 3 workers → 267 each; last takes the remainder.
        let segs = split_frames(800, 3);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].start, 0);
        assert_eq!(segs.last().unwrap().end, 799);
        // No gaps, no overlaps.
        for pair in segs.windows(2) {
            assert_eq!(pair[0].end + 1, pair[1].start);
        }
    }

    #[test]
    fn caps_workers_by_min_frames() {
        // 150 frames with 8 workers → 1 segment (below the 250-frame floor).
        assert_eq!(split_frames(150, 8).len(), 1);
        // 600 frames → at most 2 segments (floor(600/250), 300 frames each).
        assert_eq!(split_frames(600, 8).len(), 2);
    }

    #[test]
    fn zero_frames_yields_no_segments() {
        assert!(split_frames(0, 4).is_empty());
    }

    #[test]
    fn auto_jobs_respects_ceiling() {
        let (n, _) = resolve_jobs(0, 100_000);
        assert!(n >= 1 && n <= AUTO_MAX_WORKERS);
    }

    #[test]
    fn explicit_jobs_clamped() {
        // 5000 frames → frame_cap 20 > HARD_MAX 8, so explicit 99 clamps to 8.
        assert_eq!(resolve_jobs(99, 5000).0, HARD_MAX_WORKERS);
        assert_eq!(resolve_jobs(1, 1000).0, 1);
    }

    #[test]
    fn explicit_jobs_capped_by_frames() {
        // 600 frames → frame_cap 2; even --jobs 8 must not exceed it.
        let (n, bound) = resolve_jobs(8, 600);
        assert_eq!(n, 2);
        assert_eq!(bound, "frames");
        // 150 frames → 1 worker, parallel skipped entirely.
        assert_eq!(resolve_jobs(8, 150).0, 1);
    }
}
