//! A deliberately tiny static file server.
//!
//! Compositions must be loaded over `http://` rather than `file://`: ES module
//! scripts, `fetch()` of sub-composition HTML, and media all behave differently
//! under the file scheme, and WebView2 applies its own restrictions there.
//! Binding to loopback on an ephemeral port keeps rendering hermetic — nothing
//! outside this process can reach the page, and no port is ever hand-picked.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// A running loopback server rooted at one directory.
pub struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Server {
    /// Serve `dir` on an ephemeral loopback port.
    pub fn serve_dir(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let root = dir.into().canonicalize()?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = std::thread::Builder::new()
            .name("vidrender-http".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // A single stalled client must never wedge the loop.
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            handle_connection(stream, &root);
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    /// Origin plus port, e.g. `http://127.0.0.1:51234`.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Absolute URL for a path inside the served directory.
    pub fn url(&self, relative: &str) -> String {
        let trimmed = relative.trim_start_matches('/');
        format!("{}/{}", self.base_url(), trimmed)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, root: &Path) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(clone) => clone,
        Err(_) => return,
    });

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    // Consume headers; the body is irrelevant for GET. Keep Range so media
    // elements can seek within a served video without downloading it whole.
    let mut range = String::new();
    let mut header = String::new();
    while reader
        .read_line(&mut header)
        .map(|n| n > 0)
        .unwrap_or(false)
    {
        if header == "\r\n" || header == "\n" {
            break;
        }
        if header.to_ascii_lowercase().starts_with("range:") {
            range = header
                .split_once(':')
                .map(|(_, value)| value.trim().to_string())
                .unwrap_or_default();
        }
        header.clear();
    }

    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/");
    let decoded = percent_decode(path);

    let Ok(target) = resolve_within(root, &decoded) else {
        let _ = write_status(&mut stream, 403, "Forbidden", "forbidden");
        return;
    };

    match std::fs::read(&target) {
        Ok(body) => {
            let mime = mime_for(&target);
            let total = body.len();
            match parse_range(&range, total as u64) {
                Some((start, end)) => {
                    let slice = &body[start as usize..=end as usize];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\n\
                         Accept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\n\
                         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(slice);
                }
                None if !range.is_empty() => {
                    let header = format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nAccept-Ranges: bytes\r\n\
                         Content-Range: bytes */{total}\r\nContent-Length: 0\r\n\
                         Connection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(header.as_bytes());
                }
                None => {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\n\
                         Accept-Ranges: bytes\r\nContent-Length: {total}\r\n\
                         Cache-Control: no-store\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body);
                }
            }
        }
        Err(_) => {
            let _ = write_status(&mut stream, 404, "Not Found", "not found");
        }
    }
    let _ = stream.flush();
}

/// Parse one `bytes=start[-end]` / `bytes=-suffix` Range header into an
/// inclusive byte range. `None` means no usable range (full 200 response).
fn parse_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?.trim();
    let (start, end) = spec.split_once('-')?;
    let last = total - 1;
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        return (suffix > 0).then_some((total.saturating_sub(suffix), last));
    }
    let start: u64 = start.parse().ok()?;
    if start > last {
        return None;
    }
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<u64>().ok()?.min(last)
    };
    (start <= end).then_some((start, end))
}

fn write_status(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())
}

/// Map a request path onto a real file, refusing anything outside `root`.
fn resolve_within(root: &Path, request_path: &str) -> Result<PathBuf, ()> {
    let relative = request_path.trim_start_matches('/');
    let relative = if relative.is_empty() {
        "index.html"
    } else {
        relative
    };
    let candidate = root.join(relative);
    let candidate = if candidate.is_dir() {
        candidate.join("index.html")
    } else {
        candidate
    };
    let canonical = candidate.canonicalize().map_err(|_| ())?;
    canonical.starts_with(root).then_some(canonical).ok_or(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("hdr") => "application/octet-stream",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn percent_decodes_spaces_and_unicode() {
        assert_eq!(percent_decode("/a%20b"), "/a b");
        assert_eq!(percent_decode("/%E4%B8%AD"), "/中");
    }

    #[test]
    fn traversal_is_rejected() {
        let root = std::env::temp_dir();
        assert!(resolve_within(&root, "/../secret.txt").is_err());
    }

    #[test]
    fn mime_covers_the_assets_a_composition_uses() {
        assert_eq!(mime_for(Path::new("a.html")), "text/html; charset=utf-8");
        assert_eq!(
            mime_for(Path::new("a.mjs")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(mime_for(Path::new("a.webp")), "image/webp");
    }

    #[test]
    fn parses_byte_ranges() {
        assert_eq!(parse_range("bytes=0-99", 500), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-", 500), Some((100, 499)));
        assert_eq!(parse_range("bytes=-100", 500), Some((400, 499)));
        assert_eq!(parse_range("bytes=0-999", 500), Some((0, 499)));
        assert_eq!(parse_range("bytes=500-", 500), None);
        assert_eq!(parse_range("bytes=-0", 500), None);
        assert_eq!(parse_range("", 500), None);
        assert_eq!(parse_range("bytes=abc", 500), None);
    }

    #[test]
    fn range_request_returns_partial_content() {
        let dir = std::env::temp_dir().join(format!("vidrender-http-range-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("video.mp4");
        std::fs::write(&file, b"0123456789").unwrap();

        let server = Server::serve_dir(&dir).unwrap();
        let mut stream = std::net::TcpStream::connect(server.addr).unwrap();
        stream
            .write_all(b"GET /video.mp4 HTTP/1.1\r\nHost: localhost\r\nRange: bytes=2-5\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.contains("206 Partial Content"), "{response}");
        assert!(response.contains("Content-Range: bytes 2-5/10"), "{response}");
        assert!(response.ends_with("2345"), "{response}");

        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
