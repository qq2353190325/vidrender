//! `vidrender` — unified CLI shell over both render backends.
//!
//! stdout is data (JSON envelope by default), stderr is messages. Exit codes:
//! 0 success, 1 render failed, 2 usage error (clap handles the last one).

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use serde::Serialize;
use vidrender_chrome::ChromeBackendKind;
use vidrender_common::{EncoderMode, RenderOptions};

mod parallel;

/// The Chrome-bundled package ships a browser beside the binary; when present
/// it becomes the default backend. Otherwise keep the platform default.
fn default_backend() -> &'static str {
    if vidrender_chrome::cdp::bundled_browser_path().is_some() {
        return "chrome";
    }
    if cfg!(any(windows, target_os = "macos")) {
        "webview"
    } else {
        "chrome"
    }
}

#[derive(Parser)]
#[command(name = "vidrender", version, about = "Render HTML compositions to MP4")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Render a composition HTML to an MP4, then exit.
    Render {
        /// Composition HTML file or its project directory.
        input: String,
        /// Output MP4 path. Defaults to out/<name>.mp4 beside the input.
        #[arg(long)]
        output: Option<String>,
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        #[arg(long)]
        fps: Option<f64>,
        #[arg(long)]
        duration: Option<f64>,
        /// x264 quality (lower is better and bigger).
        #[arg(long, default_value_t = 18)]
        crf: u8,
        /// Encoder: pipe (zero frame files, default) or dir (write PNGs first).
        #[arg(long, default_value = "pipe", value_name = "pipe|dir")]
        encoder: String,
        /// Render only a frame range, e.g. 0-29 (inclusive, 0-based).
        #[arg(long, value_name = "START-END")]
        frames: Option<String>,
        /// Capture backend: webview (system WebView) or chrome (headless-shell).
        #[arg(long, value_name = "webview|chrome")]
        backend: Option<String>,
        /// Chrome capture mode: beginframe (default, falls back to screenshots) or screenshot.
        #[arg(long, default_value = "beginframe", value_name = "beginframe|screenshot")]
        chrome_mode: String,
        /// Emit a JSON envelope on stdout (default true; --json=false disables it).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        json: bool,
        /// Parallel workers for whole-film renders (0 = auto, ignored with --frames).
        #[arg(long, default_value_t = 0, value_name = "N")]
        jobs: usize,
    },
}

#[derive(Serialize)]
struct OkResult {
    ok: bool,
    output: String,
    elapsed_ms: u128,
}

#[derive(Serialize)]
struct ErrResult {
    ok: bool,
    error: ErrBody,
}

#[derive(Serialize)]
struct ErrBody {
    code: &'static str,
    message: String,
}

fn main() {
    let code = match Cli::parse().command {
        Command::Render {
            input,
            output,
            width,
            height,
            fps,
            duration,
            crf,
            encoder,
            frames,
            backend,
            chrome_mode,
            json,
            jobs,
        } => render(RenderArgs {
            input,
            output,
            width,
            height,
            fps,
            duration,
            crf,
            encoder,
            frames,
            backend,
            chrome_mode,
            jobs,
        }, json),
    };
    std::process::exit(code);
}

struct RenderArgs {
    input: String,
    output: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    duration: Option<f64>,
    crf: u8,
    encoder: String,
    frames: Option<String>,
    backend: Option<String>,
    chrome_mode: String,
    jobs: usize,
}

fn render(args: RenderArgs, json: bool) -> i32 {
    let started = Instant::now();
    match run(&args) {
        Ok(output) => {
            let result = OkResult {
                ok: true,
                output,
                elapsed_ms: started.elapsed().as_millis(),
            };
            if json {
                match serde_json::to_string(&result) {
                    Ok(line) => println!("{line}"),
                    Err(err) => {
                        eprintln!("failed to serialize result: {err}");
                        return 1;
                    }
                }
            }
            0
        }
        Err(err) => {
            let message = err.to_string();
            eprintln!("error: {message}");
            if json {
                let result = ErrResult {
                    ok: false,
                    error: ErrBody {
                        code: "render",
                        message,
                    },
                };
                if let Ok(line) = serde_json::to_string(&result) {
                    println!("{line}");
                }
            }
            1
        }
    }
}

fn run(args: &RenderArgs) -> Result<String> {
    let encoder = match args.encoder.to_ascii_lowercase().as_str() {
        "pipe" => EncoderMode::Pipe,
        "dir" => EncoderMode::Dir,
        other => bail!("unknown --encoder `{other}`, expected pipe|dir"),
    };
    let backend = args.backend.as_deref().unwrap_or(default_backend());

    // Parallel path: whole-film renders only (no --frames), and never inside a
    // worker process. Resolve the default output path via RenderOptions so the
    // final file lands where the single-process path would put it.
    let is_worker = std::env::var_os(parallel::WORKER_ENV).is_some();
    if !is_worker && args.frames.is_none() {
        let probe = RenderOptions {
            input: PathBuf::from(&args.input),
            output: args.output.as_ref().map(PathBuf::from),
            width: args.width,
            height: args.height,
            fps: args.fps,
            duration: args.duration,
            frames: None,
            crf: args.crf,
            encoder,
        };
        let request = probe.clone().into_request()?;
        let total = parallel::total_frames(
            &request.html_path,
            args.width,
            args.height,
            args.fps,
            args.duration,
        )?;
        let (workers, bound) = parallel::resolve_jobs(args.jobs, total);
        if workers > 1 {
            let segments = parallel::split_frames(total, workers);
            eprintln!("parallel: {workers} workers (bound by {bound}), {total} frames in {} segments", segments.len());
            let job = parallel::ParallelJob {
                input: &args.input,
                composition: request.html_path.clone(),
                width: args.width,
                height: args.height,
                fps: args.fps,
                duration: args.duration,
                crf: args.crf,
                encoder: &args.encoder,
                backend,
                chrome_mode: &args.chrome_mode,
            };
            let path = parallel::render_parallel(&job, &segments, &request.output)?;
            return Ok(path.to_string_lossy().into_owned());
        }
    }

    let options = RenderOptions {
        input: PathBuf::from(&args.input),
        output: args.output.as_ref().map(PathBuf::from),
        width: args.width,
        height: args.height,
        fps: args.fps,
        duration: args.duration,
        frames: args.frames.clone(),
        crf: args.crf,
        encoder,
    };

    let path = match backend {
        "webview" => vidrender_webview::render_webview(options)?,
        "chrome" => {
            let kind = match args.chrome_mode.as_str() {
                "beginframe" => ChromeBackendKind::BeginFrame,
                "screenshot" => ChromeBackendKind::Screenshot,
                other => bail!("unknown --chrome-mode `{other}`, expected beginframe|screenshot"),
            };
            vidrender_chrome::render_chrome(options, kind)?
        }
        other => bail!("unknown --backend `{other}`, expected webview|chrome"),
    };
    Ok(path.to_string_lossy().into_owned())
}
