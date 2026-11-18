//! `vid` — the standalone big-kernel CLI (大内核.MD §7).

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use vidrender::{parse_frame_range, render_webview, EncoderMode};

#[derive(Parser)]
#[command(name = "vid", version, about = "Render a composition to MP4 with the system WebView")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Render a composition HTML to an MP4.
    Render {
        /// Composition HTML file (or its project directory).
        input: PathBuf,
        /// Output MP4 path. Defaults to out/<name>.mp4 beside the input.
        #[arg(long)]
        output: Option<PathBuf>,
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
        /// Optional audio file to mux into the output (looped to fill the film).
        #[arg(long)]
        audio: Option<PathBuf>,
        /// Do not loop the audio when it is shorter than the video.
        #[arg(long, default_value_t = false)]
        no_loop: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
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
            audio,
            no_loop,
        } => {
            let mode = match encoder.to_ascii_lowercase().as_str() {
                "pipe" => EncoderMode::Pipe,
                "dir" => EncoderMode::Dir,
                other => anyhow::bail!("unknown --encoder `{other}`, expected pipe|dir"),
            };
            let frame_range = match &frames {
                Some(s) => Some(parse_frame_range(s)?),
                None => None,
            };
            let input = resolve_input(&input)?;
            let out = output.unwrap_or_else(|| {
                let parent = input.parent().unwrap_or_else(|| std::path::Path::new("."));
                let name = input
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "out".into());
                parent.join("out").join(format!("{name}.mp4"))
            });

            eprintln!("rendering {} -> {}", input.display(), out.display());
            let path = render_webview(vidrender::RenderRequest {
                html_path: input,
                output: out,
                width,
                height,
                fps,
                duration,
                crf,
                encoder: mode,
                frame_range,
                audio,
                loop_audio: !no_loop,
                on_progress: None,
            })
            .context("render failed")?;
            println!("wrote {}", path.display());
            Ok(())
        }
    }
}

fn resolve_input(path: &PathBuf) -> Result<PathBuf> {
    if path.is_dir() {
        for name in ["index.html", "src/index.html", "composition.html"] {
            let candidate = path.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        anyhow::bail!("no index.html found in {}", path.display());
    }
    if path.is_file() {
        return Ok(path.clone());
    }
    anyhow::bail!("{} does not exist", path.display())
}
