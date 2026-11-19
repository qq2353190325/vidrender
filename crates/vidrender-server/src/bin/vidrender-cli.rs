//! `vidrender-cli` — one-shot CLI shell for the Chrome rendering kernel.
//!
//! Same kernel as `vidrender-server` (HTTP), same `run_job()` underneath; this
//! binary exists so agents and scripts can render without starting a service:
//!
//!   vidrender-cli render <composition.html> --output out.mp4 --fps 30 --crf 20
//!
//! stdout is data (a JSON envelope), stderr is messages. Exit codes follow the
//! HyperFrames CLI convention: 0 success, 1 render failed, 2 usage error
//! (clap handles the last one). Set `HF_BROWSER_PATH` to reuse an existing
//! chrome-headless-shell instead of downloading one.

use std::time::Instant;

use clap::{Parser, Subcommand};
use serde::Serialize;
use vidrender_server::service::{run_job, RenderJob};
use vidrender_server::shell::ensure_browser;

#[derive(Parser)]
#[command(name = "vidrender-cli", version, about = "Render a composition to MP4 with the Chrome kernel")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Render a composition HTML file to an MP4, then exit.
    Render {
        /// Composition HTML file (absolute or relative to the current directory).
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
        /// Inclusive frame range, e.g. 0-29 (defaults to the whole composition).
        #[arg(long, value_name = "START-END")]
        frames: Option<String>,
        /// Optional BGM to mux into the output (looped to fill the film).
        #[arg(long)]
        audio: Option<String>,
        /// x264 quality (lower is better and bigger).
        #[arg(long, default_value_t = 18)]
        crf: u8,
        /// Capture backend: beginframe (default, falls back to CDP screenshots) or chrome.
        #[arg(long, default_value = "beginframe", value_name = "beginframe|chrome")]
        backend: Option<String>,
        /// Emit a JSON envelope on stdout (default true; `--json=false` disables it).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        json: bool,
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
            frames,
            audio,
            crf,
            backend,
            json,
        } => render(
            RenderArgs {
                input,
                output,
                width,
                height,
                fps,
                duration,
                frames,
                audio,
                crf,
                backend,
            },
            json,
        ),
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
    frames: Option<String>,
    audio: Option<String>,
    crf: u8,
    backend: Option<String>,
}

fn render(args: RenderArgs, json: bool) -> i32 {
    let started = Instant::now();
    let browser = match ensure_browser() {
        Ok(path) => path,
        Err(err) => return fail("browser", err.to_string(), json),
    };
    eprintln!("browser: {}", browser.display());

    let job = RenderJob {
        input: args.input,
        output: args.output,
        width: args.width,
        height: args.height,
        fps: args.fps,
        duration: args.duration,
        frames: args.frames,
        audio: args.audio,
        crf: Some(args.crf),
        backend: args.backend,
    };
    match run_job(job) {
        Ok(output) => {
            let result = OkResult {
                ok: true,
                output,
                elapsed_ms: started.elapsed().as_millis(),
            };
            match serde_json::to_string(&result) {
                Ok(line) => println!("{line}"),
                Err(err) => {
                    eprintln!("failed to serialize result: {err}");
                    return 1;
                }
            }
            0
        }
        // `{err:#}` 展开 anyhow 的整条 context 链；只打 `to_string()` 会得到
        // 一句没用的 "render failed"，真正的原因全在 source 里。
        Err(err) => fail("render", format!("{err:#}"), json),
    }
}

fn fail(code: &'static str, message: String, json: bool) -> i32 {
    eprintln!("error: {message}");
    if json {
        let result = ErrResult {
            ok: false,
            error: ErrBody { code, message },
        };
        if let Ok(line) = serde_json::to_string(&result) {
            println!("{line}");
        }
    }
    1
}
