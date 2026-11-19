//! `vidrender-http` — render compositions over HTTP using the Chrome backend.
//!
//! One thread per connection, with a shared gate capping concurrent renders
//! (each render owns a whole browser instance).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::Parser;
use serde::{Deserialize, Serialize};
use vidrender_chrome::{render_chrome, ChromeBackendKind};
use vidrender_common::{EncoderMode, RenderOptions};

#[derive(Parser)]
#[command(name = "vidrender-http", version, about = "Render compositions over HTTP (Chrome backend)")]
struct Cli {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 8080)]
    port: u16,
    /// Maximum concurrent renders (each owns a browser instance).
    #[arg(long, default_value_t = 1)]
    max_concurrent: usize,
}

/// POST /render body. Paths are resolved on the server's filesystem; uploading
/// compositions is deliberately out of scope.
#[derive(Debug, Deserialize)]
struct RenderJob {
    input: String,
    output: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    duration: Option<f64>,
    frames: Option<String>,
    audio: Option<String>,
    crf: Option<u8>,
    /// `beginframe` (default) or `chrome`; both fall back to CDP screenshots
    /// when beginFrame is unavailable.
    backend: Option<String>,
}

#[derive(Debug, Serialize)]
struct RenderResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    elapsed_ms: u128,
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn parse_request(stream: &mut TcpStream) -> Result<(String, String, String)> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok((method, path, String::from_utf8_lossy(&body).into_owned()))
}

fn run_job(job: RenderJob) -> Result<String> {
    let kind = match job.backend.as_deref().unwrap_or("beginframe") {
        "beginframe" => ChromeBackendKind::BeginFrame,
        "chrome" | "screenshot" => ChromeBackendKind::Screenshot,
        other => bail!("unknown backend `{other}`, expected beginframe|chrome"),
    };
    let options = RenderOptions {
        input: PathBuf::from(&job.input),
        output: job.output.map(PathBuf::from),
        width: job.width,
        height: job.height,
        fps: job.fps,
        duration: job.duration,
        frames: job.frames,
        audio: job.audio.map(PathBuf::from),
        crf: job.crf.unwrap_or(18),
        encoder: EncoderMode::Pipe,
        loop_audio: true,
    };
    let path = render_chrome(options, kind)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Caps concurrent renders: each one owns a whole browser instance.
struct RenderGate {
    active: Mutex<usize>,
    max: usize,
    available: Condvar,
}

impl RenderGate {
    fn new(max: usize) -> Self {
        Self {
            active: Mutex::new(0),
            max: max.max(1),
            available: Condvar::new(),
        }
    }

    fn acquire(&self) -> RenderPermit<'_> {
        let mut active = self.active.lock().unwrap();
        while *active >= self.max {
            active = self.available.wait(active).unwrap();
        }
        *active += 1;
        RenderPermit(self)
    }
}

struct RenderPermit<'a>(&'a RenderGate);

impl Drop for RenderPermit<'_> {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap();
        *active -= 1;
        self.0.available.notify_one();
    }
}

fn handle_connection(mut stream: TcpStream, render_gate: &RenderGate) {
    let (method, path, body) = match parse_request(&mut stream) {
        Ok(parts) => parts,
        Err(e) => {
            let response = RenderResponse {
                ok: false,
                output: None,
                error: Some(format!("bad request: {e}")),
                elapsed_ms: 0,
            };
            respond(
                &mut stream,
                "400 Bad Request",
                &serde_json::to_string(&response).unwrap(),
            );
            return;
        }
    };
    if method != "POST" || path.split('?').next() != Some("/render") {
        respond(
            &mut stream,
            "404 Not Found",
            r#"{"ok":false,"error":"use POST /render"}"#,
        );
        return;
    }
    let start = Instant::now();
    let result = serde_json::from_str::<RenderJob>(&body)
        .context("invalid JSON body")
        .and_then(|job| {
            let _permit = render_gate.acquire();
            run_job(job)
        });
    let response = match result {
        Ok(output) => RenderResponse {
            ok: true,
            output: Some(output),
            error: None,
            elapsed_ms: start.elapsed().as_millis(),
        },
        Err(e) => RenderResponse {
            ok: false,
            output: None,
            error: Some(format!("{e:#}")),
            elapsed_ms: start.elapsed().as_millis(),
        },
    };
    let status = if response.ok {
        "200 OK"
    } else {
        "500 Internal Server Error"
    };
    let text = serde_json::to_string(&response).unwrap();
    respond(&mut stream, status, &text);
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let listener = TcpListener::bind((cli.host.as_str(), cli.port))
        .with_context(|| format!("binding {}:{}", cli.host, cli.port))?;
    eprintln!(
        "listening on http://{}:{} (POST /render)",
        cli.host, cli.port
    );

    let gate = Arc::new(RenderGate::new(cli.max_concurrent));
    for connection in listener.incoming() {
        let Ok(stream) = connection else { continue };
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || handle_connection(stream, &gate));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_render_job() {
        let json = r#"{"input":"a.html","backend":"chrome","frames":"0-9","crf":20}"#;
        let job: RenderJob = serde_json::from_str(json).unwrap();
        assert_eq!(job.input, "a.html");
        assert_eq!(job.backend.as_deref(), Some("chrome"));
        assert_eq!(job.frames.as_deref(), Some("0-9"));
        assert_eq!(job.crf, Some(20));
    }
}
