//! Which Chromium captures the frames, and where it says it listens.
//!
//! Milestone M1 replaces the host, not the engine: the same
//! `chrome-headless-shell` build upstream uses is driven over CDP. This module
//! owns the browser process — finding the executable, starting it on a
//! throwaway profile, reading the endpoint it publishes — and the WebSocket the
//! protocol runs on.
//!
//! The decisions are pure functions so they can be tested without a browser;
//! only [`find_browser`], [`launch`] and [`CdpConnection::connect`] touch the
//! outside world.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{connect, Message, WebSocket};

use super::{BeginFrameResult, Surface};

/// Points at a browser executable and wins over every other lookup.
pub(crate) const BROWSER_PATH_ENV: &str = "VIDRENDER_BROWSER_PATH";

/// Env that opts into the beginFrame-only launch flags outside Linux.
pub(crate) const BEGIN_FRAME_ENV: &str = "VIDRENDER_BEGIN_FRAME";

/// Where downloaded browsers are cached, as directories under the home
/// directory. Own layout: browsers installed for other tools are not reused.
const CACHE_DIRS: [&str; 4] = [".cache", "vidrender", "chrome", "chrome-headless-shell"];

#[cfg(windows)]
const EXE_NAME: &str = "chrome-headless-shell.exe";
#[cfg(not(windows))]
const EXE_NAME: &str = "chrome-headless-shell";

/// Official install locations of a full browser, as (root, path under it),
/// tried in this order. A full browser is the last resort: it is unpinned and
/// brings its own profile machinery, but it still speaks CDP.
#[cfg(windows)]
const SYSTEM_LAYOUTS: [(&str, &str); 5] = [
    ("ProgramFiles", r"Google\Chrome\Application\chrome.exe"),
    ("ProgramFiles(x86)", r"Google\Chrome\Application\chrome.exe"),
    ("LocalAppData", r"Google\Chrome\Application\chrome.exe"),
    ("ProgramFiles", r"Microsoft\Edge\Application\msedge.exe"),
    (
        "ProgramFiles(x86)",
        r"Microsoft\Edge\Application\msedge.exe",
    ),
];

/// Where a browser executable came from. Printed at startup: without it, a
/// render that behaves oddly gives no way to tell which binary ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserSource {
    /// `VIDRENDER_BROWSER_PATH`, an explicit choice.
    Env,
    /// Bundled next to this executable in the Chrome package.
    Bundled,
    /// The pinned download in the user's cache.
    Cache,
    /// A Chrome or Edge the machine already had.
    System,
}

impl BrowserSource {
    /// Short label for the startup line.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Bundled => "bundled",
            Self::Cache => "cache",
            Self::System => "system",
        }
    }
}

/// The browser executable this host will drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Browser {
    pub(crate) path: PathBuf,
    pub(crate) source: BrowserSource,
}

/// Find a browser: explicit override, bundled with this binary, cached
/// download, then a system install.
///
/// An override that does not point at a file is skipped rather than fatal:
/// a stale override should not stop a render that can still find a browser.
pub(crate) fn find_browser() -> Result<Browser> {
    if let Some(browser) = from_env(std::env::var_os(BROWSER_PATH_ENV).as_deref()) {
        return Ok(browser);
    }
    if let Some(browser) = bundled_browser() {
        return Ok(browser);
    }

    let cache = home_dir().map(|home| cache_root(&home));
    if let Some(cache) = &cache {
        if let Some(browser) = from_cache(cache) {
            return Ok(browser);
        }
    }
    if let Some(browser) = from_system(&system_candidates()) {
        return Ok(browser);
    }

    let expected = cache.unwrap_or_else(|| PathBuf::from("~").join(CACHE_DIRS.join("/")));
    bail!(
        "no Chromium found.\n\
         Set {BROWSER_PATH_ENV} to a browser executable, use the Chrome-bundled package,\n\
         or install the pinned build:\n\
         \x20 npx @puppeteer/browsers install chrome-headless-shell\n\
         It is looked up in {}\n\
         A Chrome or Edge installed in the usual place is used as a fallback.",
        expected.display()
    )
}

/// Path to a browser shipped beside this executable (Chrome-bundled package).
/// Exposed so the CLI can default to the Chrome backend when one is present.
pub fn bundled_browser_path() -> Option<PathBuf> {
    bundled_browser().map(|browser| browser.path)
}

fn bundled_browser() -> Option<Browser> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    bundled_browser_in(dir)
}

fn bundled_browser_in(dir: &Path) -> Option<Browser> {
    [dir.join(EXE_NAME), dir.join("bin").join(EXE_NAME)]
        .into_iter()
        .find(|candidate| candidate.is_file())
        .map(|path| Browser {
            path,
            source: BrowserSource::Bundled,
        })
}

/// The cache directory under a home directory.
fn cache_root(home: &Path) -> PathBuf {
    CACHE_DIRS
        .iter()
        .fold(home.to_path_buf(), |root, dir| root.join(dir))
}

/// The explicit override, if it points at a file.
pub(crate) fn from_env(value: Option<&OsStr>) -> Option<Browser> {
    let path = value.filter(|value| !value.is_empty()).map(Path::new)?;
    path.is_file().then(|| Browser {
        path: path.to_path_buf(),
        source: BrowserSource::Env,
    })
}

/// The newest usable build in the cache, if any.
pub(crate) fn from_cache(cache_root: &Path) -> Option<Browser> {
    let path = cached_executable(cache_root)?;
    Some(Browser {
        path,
        source: BrowserSource::Cache,
    })
}

/// The first candidate that exists.
pub(crate) fn from_system(candidates: &[PathBuf]) -> Option<Browser> {
    candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .map(|path| Browser {
            path: path.clone(),
            source: BrowserSource::System,
        })
}

/// The executable of the highest version in `cache_root`.
///
/// Every version is a directory named `<platform>-<version>` holding an
/// extracted `chrome-headless-shell-<platform>/` directory; versions are
/// compared as numbers, so `152.0.7977.30` beats `99.0.4844.51`, which a
/// string comparison would not get right.
fn cached_executable(cache_root: &Path) -> Option<PathBuf> {
    let mut found: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(cache_root).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some((platform, version)) = split_platform_version(&name) else {
            continue;
        };
        let executable = entry
            .path()
            .join(format!("chrome-headless-shell-{platform}"))
            .join(EXE_NAME);
        if executable.is_file() {
            found.push((version, executable));
        }
    }
    found.sort();
    found.pop().map(|(_, executable)| executable)
}

/// Split `win64-152.0.7977.30` into its platform tag and numeric version.
fn split_platform_version(dir_name: &str) -> Option<(&str, Vec<u32>)> {
    let (platform, version) = dir_name.split_once('-')?;
    if platform.is_empty() {
        return None;
    }
    let parts: Vec<u32> = version
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    if parts.is_empty() {
        return None;
    }
    Some((platform, parts))
}

/// Where a full Chrome or Edge would be installed, if the platform has such a
/// layout.
#[cfg(windows)]
fn system_candidates() -> Vec<PathBuf> {
    SYSTEM_LAYOUTS
        .iter()
        .filter_map(|(var, layout)| {
            let root = std::env::var_os(var)?;
            (!root.is_empty()).then(|| PathBuf::from(root).join(layout))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn system_candidates() -> Vec<PathBuf> {
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(target_os = "linux")]
fn system_candidates() -> Vec<PathBuf> {
    const NAMES: [&str; 4] = [
        "google-chrome",
        "chromium",
        "chromium-browser",
        "chrome-headless-shell",
    ];
    let mut found = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in NAMES {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    found.push(candidate);
                }
            }
        }
    }
    found.extend(
        [
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
        ]
        .iter()
        .map(PathBuf::from),
    );
    found
}

/// The user's home directory, without pulling in a crate for it.
fn home_dir() -> Option<PathBuf> {
    ["USERPROFILE", "HOME"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// What `<user-data-dir>/DevToolsActivePort` announces.
///
/// Written by the browser itself once it is listening, which makes it a better
/// source than scraping stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DevToolsEndpoint {
    pub(crate) port: u16,
    /// Browser-level WebSocket path, normally `/devtools/browser/<uuid>`.
    pub(crate) browser_path: String,
}

impl DevToolsEndpoint {
    /// The URL the CDP client dials.
    pub(crate) fn websocket_url(&self) -> String {
        format!("ws://127.0.0.1:{}{}", self.port, self.browser_path)
    }
}

/// Parse the two lines of `DevToolsActivePort`.
///
/// The file has exactly two lines — port, then browser path — but a trailing
/// newline and CRLF line endings are both normal, so blank lines are ignored.
pub(crate) fn parse_devtools_active_port(text: &str) -> Result<DevToolsEndpoint> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());

    let port_text = lines
        .next()
        .context("DevToolsActivePort was empty — the browser never started listening")?;
    let browser_path = lines
        .next()
        .context("DevToolsActivePort had a port but no WebSocket path")?;

    let port: u16 = port_text
        .parse()
        .with_context(|| format!("DevToolsActivePort had a non-numeric port {port_text:?}"))?;
    if port == 0 {
        bail!("DevToolsActivePort reported port 0 — the browser failed to pick one");
    }
    if !browser_path.starts_with('/') {
        bail!("DevToolsActivePort path {browser_path:?} is not absolute");
    }

    Ok(DevToolsEndpoint {
        port,
        browser_path: browser_path.to_string(),
    })
}

/// How long the browser is given to publish its endpoint before the launch is
/// called failed. Generous: a cold start on Windows takes seconds.
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the endpoint file is re-read while waiting.
const ENDPOINT_POLL: Duration = Duration::from_millis(50);

/// A browser process this capture loop owns.
///
/// The profile is a throwaway directory. A real profile would be written to
/// frame by frame, and a shared one would let two renders collide.
pub(crate) struct BrowserProcess {
    child: Child,
    user_data_dir: PathBuf,
    endpoint: DevToolsEndpoint,
}

impl BrowserProcess {
    pub(crate) fn endpoint(&self) -> &DevToolsEndpoint {
        &self.endpoint
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        // Cleanup also has to run when the capture loop bails out, which is why
        // it lives here instead of at the end of a happy path.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.user_data_dir);
    }
}

/// Start `browser` on a throwaway profile and wait until it listens.
pub(crate) fn launch(browser: &Browser) -> Result<BrowserProcess> {
    let user_data_dir = profile_dir()?;
    let log = user_data_dir.join("stderr.log");

    let mut child = match spawn(&browser.path, &user_data_dir, &log) {
        Ok(child) => child,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&user_data_dir);
            return Err(err);
        }
    };

    match wait_for_endpoint(&user_data_dir, &mut child, &log) {
        Ok(endpoint) => Ok(BrowserProcess {
            child,
            user_data_dir,
            endpoint,
        }),
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&user_data_dir);
            Err(err)
        }
    }
}

/// The command line from plan §4.2.
///
/// `--remote-debugging-port=0` makes the browser pick a free port, so two
/// renders never compete for one; the port is then read from
/// `DevToolsActivePort`. `--disable-gpu` is deliberately absent: it can change
/// how a composition composites, and the plan defers that decision until a
/// frame proves it necessary.
///
/// beginFrame-only flags are added on Linux headless-shell (or with the
/// explicit `VIDRENDER_BEGIN_FRAME` opt-in). On Windows they must be stripped: without
/// compositor ticks, `--deterministic-mode` makes `Page.captureScreenshot` hang.
pub(crate) fn launch_args(user_data_dir: &Path) -> Vec<String> {
    let mut args = vec![
        "--headless".to_string(),
        "--remote-debugging-port=0".to_string(),
        format!("--user-data-dir={}", user_data_dir.display()),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--hide-scrollbars".to_string(),
    ];
    if cfg!(target_os = "linux") || std::env::var_os(BEGIN_FRAME_ENV).is_some() {
        args.extend(
            [
                "--deterministic-mode",
                "--enable-begin-frame-control",
                "--disable-new-content-rendering-timeout",
                "--run-all-compositor-stages-before-draw",
                "--disable-threaded-animation",
                "--disable-threaded-scrolling",
                "--disable-checker-imaging",
                "--disable-image-animation-resync",
                "--enable-surface-synchronization",
            ]
            .iter()
            .map(|flag| (*flag).to_string()),
        );
    }
    args.push("about:blank".to_string());
    args
}

fn spawn(browser: &Path, user_data_dir: &Path, log: &Path) -> Result<Child> {
    let stderr =
        std::fs::File::create(log).with_context(|| format!("creating {}", log.display()))?;
    Command::new(browser)
        .args(launch_args(user_data_dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Kept in the profile directory rather than discarded: when a launch
        // fails, the last lines are the only explanation there is.
        .stderr(Stdio::from(stderr))
        .spawn()
        .with_context(|| format!("starting {}", browser.display()))
}

/// Wait for `DevToolsActivePort`, the file the browser writes once it listens.
fn wait_for_endpoint(dir: &Path, child: &mut Child, log: &Path) -> Result<DevToolsEndpoint> {
    let path = dir.join("DevToolsActivePort");
    let deadline = Instant::now() + ENDPOINT_TIMEOUT;
    let mut last_read: Option<String> = None;

    loop {
        // A half-written file is normal for a few milliseconds, so a parse
        // failure is remembered rather than reported — until the deadline.
        if let Ok(text) = std::fs::read_to_string(&path) {
            match parse_devtools_active_port(&text) {
                Ok(endpoint) => return Ok(endpoint),
                Err(err) => last_read = Some(format!("{err:#}")),
            }
        }
        if let Some(status) = child.try_wait().context("checking on the browser")? {
            bail!(
                "the browser exited before it started listening ({status})\n{}",
                log_tail(log)
            );
        }
        if Instant::now() >= deadline {
            let hint = last_read
                .map(|err| format!("\nlast read: {err}"))
                .unwrap_or_default();
            bail!(
                "the browser did not publish {} within {}s{hint}",
                path.display(),
                ENDPOINT_TIMEOUT.as_secs()
            );
        }
        std::thread::sleep(ENDPOINT_POLL);
    }
}

/// The last few lines the browser printed, for a launch failure.
fn log_tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines.split_off(lines.len().saturating_sub(8)).join("\n");
    if tail.is_empty() {
        "the browser printed nothing".to_string()
    } else {
        tail
    }
}

fn profile_dir() -> Result<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("hf-chromium-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("creating the throwaway profile at {}", dir.display()))?;
    Ok(dir)
}

/// One event the browser pushed while a reply was being awaited.
#[derive(Debug, Clone)]
pub(crate) struct CdpEvent {
    pub(crate) method: String,
    pub(crate) params: serde_json::Value,
}

/// One frame off the socket, classified.
#[derive(Debug, Clone)]
enum Incoming {
    Reply {
        id: u64,
        value: serde_json::Value,
    },
    Event(CdpEvent),
    /// A frame CDP's own documentation does not describe. Ignored, not fatal:
    /// an unknown message must not kill a render.
    Other,
}

/// One WebSocket to the browser, speaking JSON-RPC.
///
/// CDP multiplexes replies and events onto the same socket, so a call reads
/// until it sees its own `id`. Events that arrive in the meantime are kept
/// rather than dropped: a page on loopback can finish loading before the reply
/// to the `Page.navigate` that started it, and a discarded
/// `Page.loadEventFired` would then be waited for forever.
pub(crate) struct CdpConnection {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    /// Set once `Target.attachToTarget` hands out a session; every later
    /// command is scoped to that page.
    session: Option<String>,
    events: VecDeque<CdpEvent>,
}

impl CdpConnection {
    /// Dial the endpoint the browser published.
    pub(crate) fn connect(endpoint: &DevToolsEndpoint) -> Result<Self> {
        let url = endpoint.websocket_url();
        let (socket, _response) =
            connect(url.as_str()).with_context(|| format!("opening the CDP socket at {url}"))?;
        Ok(Self {
            socket,
            next_id: 0,
            session: None,
            events: VecDeque::new(),
        })
    }

    /// Scope every later command to `session`.
    pub(crate) fn set_session(&mut self, session: String) {
        self.session = Some(session);
    }

    /// Send one command and wait for its result.
    pub(crate) fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.next_id += 1;
        let id = self.next_id;
        let request = request_json(id, method, &params, self.session.as_deref());
        // Profile the hot CDP calls separately (WebSocket JSON + round trip).
        let _cdp_timer = match method {
            "Page.captureScreenshot" => {
                Some(vidrender_common::profile::Timer::new("chrome CDP screenshot(ws)"))
            }
            "Runtime.evaluate" => {
                Some(vidrender_common::profile::Timer::new("chrome CDP evaluate(ws)"))
            }
            "HeadlessExperimental.beginFrame" => {
                Some(vidrender_common::profile::Timer::new("chrome CDP beginFrame(ws)"))
            }
            _ => None,
        };
        self.socket
            .send(Message::Text(request.to_string().into()))
            .with_context(|| format!("sending {method}"))?;

        loop {
            let incoming = self
                .read_incoming()
                .with_context(|| format!("waiting for the reply to {method}"))?;
            match incoming {
                Incoming::Reply { id: reply, value } if reply == id => return reply_result(&value),
                // Calls are strictly one at a time, so any other reply belongs
                // to something this connection stopped waiting for.
                Incoming::Reply { .. } => continue,
                Incoming::Event(event) => self.events.push_back(event),
                Incoming::Other => continue,
            }
        }
    }

    /// Wait for one event by method name, including one that already arrived.
    pub(crate) fn wait_for_event(&mut self, method: &str) -> Result<serde_json::Value> {
        if let Some(index) = self.events.iter().position(|event| event.method == method) {
            let event = self.events.remove(index).expect("just found it");
            return Ok(event.params);
        }
        loop {
            match self.read_incoming()? {
                Incoming::Event(event) if event.method == method => return Ok(event.params),
                Incoming::Event(event) => self.events.push_back(event),
                // Nothing here is waiting for a reply.
                Incoming::Reply { .. } | Incoming::Other => continue,
            }
        }
    }

    fn read_incoming(&mut self) -> Result<Incoming> {
        loop {
            let message = self.socket.read().context("reading from the browser")?;
            let text = match message {
                Message::Text(text) => text.as_str().to_owned(),
                Message::Close(frame) => bail!(
                    "the browser closed the CDP socket{}",
                    frame
                        .map(|frame| format!(": {}", frame.reason))
                        .unwrap_or_default()
                ),
                // Ping, pong and raw frames carry no protocol payload.
                _ => continue,
            };
            return parse_message(&text);
        }
    }
}

/// Classify one CDP frame.
fn parse_message(text: &str) -> Result<Incoming> {
    let value: serde_json::Value = serde_json::from_str(text).with_context(|| {
        format!(
            "CDP sent a message that is not JSON: {}",
            super::truncate(text)
        )
    })?;
    if let Some(id) = value.get("id").and_then(serde_json::Value::as_u64) {
        return Ok(Incoming::Reply { id, value });
    }
    if let Some(method) = value.get("method").and_then(serde_json::Value::as_str) {
        return Ok(Incoming::Event(CdpEvent {
            method: method.to_string(),
            params: value
                .get("params")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        }));
    }
    Ok(Incoming::Other)
}

/// Unwrap a reply: its `result` on success, the CDP error otherwise.
fn reply_result(value: &serde_json::Value) -> Result<serde_json::Value> {
    if let Some(error) = value.get("error") {
        let code = error
            .get("code")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let text = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("no message");
        bail!("CDP returned error {code}: {text}");
    }
    Ok(value
        .get("result")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

/// Build one request frame. `sessionId` is what makes a command page-scoped.
fn request_json(
    id: u64,
    method: &str,
    params: &serde_json::Value,
    session: Option<&str>,
) -> serde_json::Value {
    let mut request = serde_json::json!({ "id": id, "method": method, "params": params });
    if let Some(session) = session {
        request["sessionId"] = serde_json::Value::String(session.to_string());
    }
    request
}

/// The M1 backend: a pinned Chromium, driven frame by frame over CDP.
pub(crate) struct ChromiumSurface {
    // Declared before the process so dropping the surface closes the socket
    // before the browser underneath it goes away.
    cdp: CdpConnection,
    /// Kept only for its `Drop`, which kills the browser and deletes the
    /// throwaway profile.
    _process: BrowserProcess,
}

impl ChromiumSurface {
    /// Start a browser, open one page target, and wire a session to it.
    pub(crate) fn open(browser: &Browser, width: u32, height: u32) -> Result<Self> {
        println!(
            "  browser       {} ({})",
            browser.path.display(),
            browser.source.as_str()
        );

        let process = launch(browser)?;
        let mut cdp = CdpConnection::connect(process.endpoint())?;

        let target = cdp.call(
            "Target.createTarget",
            serde_json::json!({ "url": "about:blank" }),
        )?;
        let target_id = target
            .get("targetId")
            .and_then(serde_json::Value::as_str)
            .context("Target.createTarget returned no targetId")?
            .to_string();
        let attached = cdp.call(
            "Target.attachToTarget",
            serde_json::json!({ "targetId": target_id, "flatten": true }),
        )?;
        let session = attached
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .context("Target.attachToTarget returned no sessionId")?
            .to_string();
        cdp.set_session(session);

        cdp.call("Page.enable", serde_json::json!({}))?;

        let mut surface = Self {
            cdp,
            _process: process,
        };
        surface.set_viewport(width, height)?;
        Ok(surface)
    }

    /// Evaluate a script in the page and wait for the promise it returns.
    fn evaluate(&mut self, expression: &str) -> Result<()> {
        let result = self.cdp.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": expression,
                "awaitPromise": true,
                "returnByValue": true
            }),
        )?;
        if let Some(exception) = result.get("exceptionDetails") {
            let text = exception
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("the page script threw");
            let detail = exception
                .get("exception")
                .and_then(|exception| exception.get("description"))
                .and_then(serde_json::Value::as_str);
            bail!(
                "{text}{}",
                detail
                    .map(|detail| format!(": {detail}"))
                    .unwrap_or_default()
            );
        }
        Ok(())
    }
}

impl Surface for ChromiumSurface {
    fn load(&mut self, url: &str) -> Result<()> {
        let navigation = self
            .cdp
            .call("Page.navigate", serde_json::json!({ "url": url }))?;
        if let Some(error) = navigation
            .get("errorText")
            .and_then(serde_json::Value::as_str)
        {
            bail!("navigating to {url} failed: {error}");
        }
        // `Page.loadEventFired` fires before webfonts settle; without this wait
        // the first frame can lay out with fallback metrics.
        self.cdp.wait_for_event("Page.loadEventFired")?;
        self.evaluate("document.fonts.ready.then(() => true)")
    }

    fn set_viewport(&mut self, width: u32, height: u32) -> Result<()> {
        // `deviceScaleFactor: 1` keeps screenshot pixels equal to the declared
        // composition size, whatever the display's own scale is.
        self.cdp.call(
            "Emulation.setDeviceMetricsOverride",
            serde_json::json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": 1,
                "mobile": false
            }),
        )?;
        Ok(())
    }

    fn seek(&mut self, seconds: f64) -> Result<()> {
        self.evaluate(&super::seek_script(seconds))
    }

    fn evaluate(&mut self, script: &str) -> Result<()> {
        // Delegate to the inherent Runtime.evaluate implementation rather than
        // the trait's default (which bails).
        ChromiumSurface::evaluate(self, script)
    }

    fn capture_png(&mut self) -> Result<Vec<u8>> {
        let screenshot = self.cdp.call(
            "Page.captureScreenshot",
            serde_json::json!({ "format": "png", "captureBeyondViewport": false }),
        )?;
        let data = screenshot
            .get("data")
            .and_then(serde_json::Value::as_str)
            .context("Page.captureScreenshot returned no data")?;
        super::base64_decode(data)
    }

    fn capture_jpeg(&mut self) -> Result<Vec<u8>> {
        let screenshot = self.cdp.call(
            "Page.captureScreenshot",
            serde_json::json!({ "format": "jpeg", "quality": 80, "captureBeyondViewport": false }),
        )?;
        let data = screenshot
            .get("data")
            .and_then(serde_json::Value::as_str)
            .context("Page.captureScreenshot returned no data")?;
        super::base64_decode(data)
    }

    fn begin_frame_enable(&mut self) -> Result<()> {
        self.cdp
            .call("HeadlessExperimental.enable", serde_json::json!({}))?;
        Ok(())
    }

    fn begin_frame(
        &mut self,
        frame_time_ticks: u64,
        interval_ms: f64,
        no_display_updates: bool,
        screenshot: bool,
    ) -> Result<BeginFrameResult> {
        let mut params = serde_json::json!({
            "frameTimeTicks": frame_time_ticks,
            "interval": interval_ms,
            "noDisplayUpdates": no_display_updates,
        });
        if screenshot {
            // Match the frame-stream format the encoder expects: default is
            // JPEG q80 (-vcodec mjpeg); VIDRENDER_SHOT_FORMAT=png opts into the
            // lossless path. A mismatch makes ffmpeg fail at finish().
            params["screenshot"] =
                if std::env::var("VIDRENDER_SHOT_FORMAT").as_deref() == Ok("png") {
                    serde_json::json!({ "format": "png", "optimizeForSpeed": true })
                } else {
                    serde_json::json!({ "format": "jpeg", "quality": 80 })
                };
        }
        let result = self.cdp.call("HeadlessExperimental.beginFrame", params)?;
        Ok(BeginFrameResult {
            has_damage: result
                .get("hasDamage")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            screenshot_base64: result
                .get("screenshotData")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory that cleans itself up, so a failing assertion cannot
    /// leave debris in the cache layout under test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("hf-webview-{}-{label}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("creating the scratch directory");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        /// Lay out one cached build and return its executable path.
        fn add_build(&self, version: &str) -> PathBuf {
            let platform = "win64";
            let executable = self
                .path()
                .join(format!("{platform}-{version}"))
                .join(format!("chrome-headless-shell-{platform}"))
                .join(EXE_NAME);
            std::fs::create_dir_all(executable.parent().unwrap())
                .expect("creating the build directory");
            std::fs::write(&executable, b"not really a browser")
                .expect("writing the fake executable");
            executable
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn version_of(dir_name: &str) -> Vec<u32> {
        split_platform_version(dir_name)
            .unwrap_or_else(|| panic!("{dir_name} should parse as <platform>-<version>"))
            .1
    }

    #[test]
    fn the_two_lines_of_devtools_active_port_are_parsed() {
        let endpoint = parse_devtools_active_port("9222\n/devtools/browser/6f1c-4b02\n").unwrap();
        assert_eq!(endpoint.port, 9222);
        assert_eq!(endpoint.browser_path, "/devtools/browser/6f1c-4b02");
    }

    #[test]
    fn devtools_active_port_tolerates_crlf() {
        let endpoint = parse_devtools_active_port("51234\r\n/devtools/browser/a1\r\n").unwrap();
        assert_eq!(endpoint.port, 51234);
        assert_eq!(
            endpoint.websocket_url(),
            "ws://127.0.0.1:51234/devtools/browser/a1"
        );
    }

    #[test]
    fn an_empty_devtools_active_port_is_an_error() {
        assert!(parse_devtools_active_port("").is_err());
        assert!(parse_devtools_active_port("\n\n").is_err());
    }

    #[test]
    fn a_devtools_active_port_without_its_second_line_is_an_error() {
        assert!(parse_devtools_active_port("9222\n").is_err());
        assert!(parse_devtools_active_port("9222").is_err());
    }

    #[test]
    fn a_port_of_zero_is_rejected() {
        // Chrome writes 0 before it has chosen a port; treating that as usable
        // would mean dialing a port nobody listens on.
        assert!(parse_devtools_active_port("0\n/devtools/browser/x\n").is_err());
    }

    #[test]
    fn a_relative_websocket_path_is_rejected() {
        assert!(parse_devtools_active_port("9222\ndevtools/browser/x\n").is_err());
    }

    #[test]
    fn a_non_numeric_port_is_rejected() {
        assert!(parse_devtools_active_port("http\n/devtools/browser/x\n").is_err());
    }

    #[test]
    fn versions_compare_as_numbers_not_strings() {
        assert!(version_of("win64-152.0.7977.30") > version_of("win64-150.0.7871.124"));
        // 99 < 152 numerically, even though "99" > "152" as a string.
        assert!(version_of("win64-152.0.7977.30") > version_of("win64-99.0.4844.51"));
        assert!(version_of("win64-152.0.7977.30") > version_of("win64-152.0.7.30"));
    }

    #[test]
    fn directory_names_that_are_not_a_build_are_ignored() {
        assert!(split_platform_version("homepage").is_none());
        assert!(split_platform_version("win64-latest").is_none());
        assert!(split_platform_version("win64-").is_none());
        assert!(split_platform_version("-152.0.7977.30").is_none());
        assert_eq!(
            split_platform_version("win64-152.0.7977.30").unwrap().0,
            "win64"
        );
    }

    #[test]
    fn the_newest_cached_build_wins() {
        let cache = TempDir::new("newest");
        cache.add_build("150.0.7871.124");
        let newest = cache.add_build("152.0.7977.30");
        // A build whose directory has no extracted executable must not win.
        std::fs::create_dir_all(
            cache
                .path()
                .join("win64-160.0.0.0")
                .join("chrome-headless-shell-win64"),
        )
        .unwrap();

        let browser = from_cache(cache.path()).expect("the cache holds two usable builds");
        assert_eq!(browser.path, newest);
        assert_eq!(browser.source, BrowserSource::Cache);
    }

    #[test]
    fn an_empty_cache_is_not_a_browser() {
        let cache = TempDir::new("empty");
        assert!(from_cache(cache.path()).is_none());
        assert!(from_cache(&cache.path().join("does-not-exist")).is_none());
    }

    #[test]
    fn the_cache_directory_is_vidrender_specific() {
        assert_eq!(
            cache_root(Path::new("home")),
            Path::new("home/.cache/vidrender/chrome/chrome-headless-shell")
        );
    }

    #[test]
    fn a_browser_bundled_beside_the_binary_is_used() {
        let dir = TempDir::new("bundled");
        let executable = dir.path().join(EXE_NAME);
        std::fs::write(&executable, b"not really a browser").unwrap();

        let browser = bundled_browser_in(dir.path()).expect("the bundled build exists");
        assert_eq!(browser.path, executable);
        assert_eq!(browser.source, BrowserSource::Bundled);
        assert!(bundled_browser_in(&dir.path().join("empty")).is_none());
    }

    #[test]
    fn an_override_that_points_at_a_file_is_used() {
        let dir = TempDir::new("env");
        let executable = dir.path().join("chrome-headless-shell.exe");
        std::fs::write(&executable, b"not really a browser").unwrap();

        let browser = from_env(Some(executable.as_os_str())).expect("the override exists");
        assert_eq!(browser.path, executable);
        assert_eq!(browser.source, BrowserSource::Env);
    }

    #[test]
    fn an_override_that_points_nowhere_falls_through() {
        let dir = TempDir::new("env-missing");
        let missing = dir.path().join("chrome-headless-shell.exe");

        assert!(from_env(Some(missing.as_os_str())).is_none());
        assert!(from_env(Some(OsStr::new(""))).is_none());
        assert!(from_env(None).is_none());
    }

    #[test]
    fn the_first_existing_system_candidate_wins() {
        let dir = TempDir::new("system");
        let present = dir.path().join("msedge.exe");
        std::fs::write(&present, b"not really a browser").unwrap();
        let candidates = vec![dir.path().join("chrome.exe"), present.clone()];

        let browser = from_system(&candidates).expect("the second candidate exists");
        assert_eq!(browser.path, present);
        assert_eq!(browser.source, BrowserSource::System);
        assert!(from_system(&[dir.path().join("chrome.exe")]).is_none());
    }

    /// Not in the default run: it depends on what this machine has installed.
    /// Run it by hand, once, after touching the discovery order:
    /// `cargo test -p hf-webview -- --ignored --nocapture`
    #[test]
    #[ignore = "depends on the machine's installed browsers"]
    fn a_browser_is_found_on_this_machine() {
        let browser = find_browser().expect("a browser on this machine");
        println!(
            "found {} ({})",
            browser.path.display(),
            browser.source.as_str()
        );
        assert!(browser.path.is_file());
    }

    #[test]
    fn the_launch_flags_match_the_plan() {
        let args = launch_args(Path::new("C:\\tmp\\profile"));

        assert!(args.contains(&"--headless".to_string()));
        assert!(args.contains(&"--remote-debugging-port=0".to_string()));
        assert!(args.contains(&"--user-data-dir=C:\\tmp\\profile".to_string()));
        assert!(args.contains(&"--no-first-run".to_string()));
        assert!(args.contains(&"--no-default-browser-check".to_string()));
        assert!(args.contains(&"--hide-scrollbars".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("about:blank"));
        // Deliberate: `--disable-gpu` can change how a composition composites,
        // and the plan keeps it out until a frame proves it necessary.
        assert!(!args.iter().any(|arg| arg.starts_with("--disable-gpu")));
    }

    #[test]
    fn beginframe_flags_are_opt_in() {
        // Windows default: no beginFrame flags (they would hang screenshot fallback).
        if cfg!(not(target_os = "linux")) && std::env::var_os(BEGIN_FRAME_ENV).is_none() {
            let args = launch_args(Path::new("C:\\tmp\\profile"));
            assert!(!args.iter().any(|arg| arg == "--deterministic-mode"));
        }

        // Explicit opt-in adds the full beginFrame-only flag set, and the page
        // argument still comes last.
        std::env::set_var(BEGIN_FRAME_ENV, "1");
        let args = launch_args(Path::new("C:\\tmp\\profile"));
        std::env::remove_var(BEGIN_FRAME_ENV);
        for flag in [
            "--deterministic-mode",
            "--enable-begin-frame-control",
            "--disable-new-content-rendering-timeout",
            "--run-all-compositor-stages-before-draw",
            "--disable-threaded-animation",
            "--disable-threaded-scrolling",
            "--disable-checker-imaging",
            "--disable-image-animation-resync",
            "--enable-surface-synchronization",
        ] {
            assert!(args.iter().any(|arg| arg == flag), "missing {flag}");
        }
        assert_eq!(args.last().map(String::as_str), Some("about:blank"));
    }

    fn json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).expect("valid JSON")
    }

    #[test]
    fn a_reply_is_classified_with_its_id() {
        match parse_message(r#"{"id":7,"result":{"ok":true}}"#).unwrap() {
            Incoming::Reply { id, value } => {
                assert_eq!(id, 7);
                assert_eq!(value["result"]["ok"], true);
            }
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    #[test]
    fn an_event_carries_its_method_and_params() {
        let event = parse_message(r#"{"method":"Page.loadEventFired","params":{"timestamp":1.5}}"#)
            .unwrap();
        match event {
            Incoming::Event(event) => {
                assert_eq!(event.method, "Page.loadEventFired");
                assert_eq!(event.params["timestamp"], 1.5);
            }
            other => panic!("expected an event, got {other:?}"),
        }
    }

    #[test]
    fn a_message_that_is_neither_a_reply_nor_an_event_is_ignored() {
        assert!(matches!(parse_message("{}").unwrap(), Incoming::Other));
    }

    #[test]
    fn a_non_json_message_is_an_error() {
        assert!(parse_message("<html>not json</html>").is_err());
    }

    #[test]
    fn a_result_is_unwrapped_from_the_reply() {
        let reply = json(r#"{"id":3,"result":{"product":"HeadlessChrome/152.0.7977.30"}}"#);
        assert_eq!(
            reply_result(&reply).unwrap()["product"],
            "HeadlessChrome/152.0.7977.30"
        );
    }

    #[test]
    fn a_reply_without_a_result_is_null() {
        assert_eq!(
            reply_result(&json(r#"{"id":3}"#)).unwrap(),
            serde_json::Value::Null
        );
    }

    #[test]
    fn a_cdp_error_carries_its_message_and_code() {
        let reply = json(r#"{"id":3,"error":{"code":-32601,"message":"'Foo.bar' wasn't found"}}"#);
        let err = reply_result(&reply).unwrap_err().to_string();
        assert!(err.contains("-32601"), "{err}");
        assert!(err.contains("Foo.bar"), "{err}");
    }

    #[test]
    fn a_session_scopes_the_request() {
        let scoped = request_json(3, "Page.enable", &json("{}"), Some("SESSION-1"));
        assert_eq!(scoped["id"], 3);
        assert_eq!(scoped["method"], "Page.enable");
        assert_eq!(scoped["sessionId"], "SESSION-1");

        let browser_level = request_json(4, "Target.createTarget", &json("{}"), None);
        assert!(browser_level.get("sessionId").is_none());
    }

    /// The step-4 milestone, end to end: a real browser loads a real page from
    /// the local server, and a seek both moves the DOM and the pixels.
    /// `cargo test -p hf-webview -- --ignored --nocapture`
    #[test]
    #[ignore = "starts a real browser"]
    fn a_page_is_seeked_and_captured_at_the_requested_size() {
        let dir = TempDir::new("surface");
        std::fs::write(
            dir.path().join("index.html"),
            r##"<!doctype html>
<html><body style="margin:0;background:#000">
<script>
  window.__timelines = {
    main: { time: function (t) { document.body.style.background = t > 0.5 ? "#fff" : "#000"; } }
  };
</script>
</body></html>"##,
        )
        .unwrap();

        let server = vidrender_common::http_server::Server::serve_dir(dir.path())
            .expect("serving the fixture");
        let browser = find_browser().expect("a browser on this machine");
        let mut surface = ChromiumSurface::open(&browser, 320, 180).expect("opening the surface");
        surface
            .load(&server.url("index.html"))
            .expect("loading the page");

        surface.seek(0.0).expect("seek to the start");
        let start = surface.capture_png().expect("capturing the first frame");
        surface.seek(1.0).expect("seek to the end");
        let end = surface.capture_png().expect("capturing the second frame");

        assert_eq!(
            png_size(&start),
            (320, 180),
            "capture is not viewport-sized"
        );
        assert!(start != end, "seek did not change the picture");
    }

    /// Width and height out of a PNG's `IHDR` chunk: the size is the first
    /// thing that breaks when the viewport override is wrong.
    fn png_size(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
        assert_eq!(&png[12..16], b"IHDR", "PNG does not start with IHDR");
        let width = u32::from_be_bytes(png[16..20].try_into().expect("width"));
        let height = u32::from_be_bytes(png[20..24].try_into().expect("height"));
        (width, height)
    }

    /// The step-2 milestone, end to end: real process, real handshake, real
    /// reply. `cargo test -p hf-webview -- --ignored --nocapture`
    #[test]
    #[ignore = "starts a real browser"]
    fn a_real_browser_answers_a_cdp_call() {
        let browser = find_browser().expect("a browser on this machine");
        println!(
            "browser {} ({})",
            browser.path.display(),
            browser.source.as_str()
        );

        let process = launch(&browser).expect("launching the browser");
        println!("endpoint {}", process.endpoint().websocket_url());

        let mut cdp = CdpConnection::connect(process.endpoint()).expect("opening the CDP socket");
        let version = cdp
            .call("Browser.getVersion", serde_json::json!({}))
            .expect("Browser.getVersion");
        let product = version["product"].as_str().unwrap_or_default();
        println!("product {product}");
        assert!(
            product.contains("HeadlessChrome"),
            "unexpected product: {product:?}"
        );
    }
}
