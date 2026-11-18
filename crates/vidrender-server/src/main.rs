//! `vidrender-server` — render composition files over HTTP.

use std::net::TcpListener;
use std::sync::Arc;

use vidrender_server::service::RenderGate;

use anyhow::{Context, Result};

fn arg(name: &str, default: &str) -> String {
    let mut args = std::env::args();
    while let Some(item) = args.next() {
        if item == name {
            return args.next().unwrap_or_else(|| default.to_string());
        }
    }
    default.to_string()
}

fn main() -> Result<()> {
    let host = arg("--host", "127.0.0.1");
    let port: u16 = arg("--port", "8080")
        .parse()
        .context("--port must be a number")?;
    let max_concurrent: usize = arg("--max-concurrent", "1")
        .parse()
        .context("--max-concurrent must be a number")?;

    let browser = vidrender_server::shell::ensure_browser()?;
    eprintln!("browser: {}", browser.display());

    let listener = TcpListener::bind((host.as_str(), port))
        .with_context(|| format!("binding {host}:{port}"))?;
    eprintln!("listening on http://{host}:{port} (POST /render)");

    let gate = Arc::new(RenderGate::new(max_concurrent));
    for connection in listener.incoming() {
        let Ok(stream) = connection else { continue };
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            vidrender_server::service::handle_connection(stream, &gate);
        });
    }
    Ok(())
}
