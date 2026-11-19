//! Windows backend: WebView2 on a hidden off-screen window, driven via CDP.
//!
//! No wry/tao: every WebView2 call is synchronised by webview2-com's
//! `wait_for_async_operation` / `wait_with_pump`, which pump the Win32 message
//! queue. A blocker-style loop is simpler and has no event loop to fight.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2Environment, ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Environment,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SetLayeredWindowAttributes, ShowWindow, LWA_ALPHA,
    SW_SHOWNOACTIVATE, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP,
};

use vidrender_common::{ready_script, seek_script, CaptureBackend, FrameBytes};

const OFFSCREEN: i32 = -32000;

/// A live WebView2 instance plus its host window.
pub struct SystemWebViewBackend {
    window: HWND,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    width: u32,
    height: u32,
}

impl SystemWebViewBackend {
    /// Create the hidden window and boot WebView2 at the given viewport size.
    /// `fps` is unused on Windows (the CDP path carries no frame pacing).
    pub fn new(width: u32, height: u32, _fps: f64) -> Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() };

        // 宿主窗口必须保持 "shown" 才能让 WebView2 正常出帧，但绝不能被用户看见：
        //   · WS_EX_TOOLWINDOW —— 不进任务栏 / Alt-Tab；
        //   · WS_EX_LAYERED + alpha 0 —— 整窗（含 WebView2 子窗口）完全透明。
        // 只靠 OFFSCREEN 坐标不够：Windows 在 DPI / 多显示器下可能把窗口夹回可见区域，
        // 实测会看到一个黑色大窗口（2026-11-19）。
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                windows::core::w!("STATIC"),
                windows::core::w!("vidrender host"),
                WS_POPUP,
                OFFSCREEN,
                OFFSCREEN,
                width as i32,
                height as i32,
                None,
                None,
                None,
                None,
            )
        }
        .context("creating off-screen host window")?;
        unsafe {
            let _ = SetLayeredWindowAttributes(window, Default::default(), 0, LWA_ALPHA);
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }

        let environment = create_environment()?;
        let (tx, rx) = mpsc::channel();
        let scoped = environment.clone();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                scoped
                    .CreateCoreWebView2Controller(window, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |error_code, controller| {
                error_code?;
                let _ = tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                Ok(())
            }),
        )
        .context("creating WebView2 controller")?;
        let controller: ICoreWebView2Controller = rx
            .recv()
            .context("controller channel closed")?
            .map_err(|e| anyhow!("{e}"))?;

        unsafe {
            controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            })?;
            controller.SetIsVisible(true)?;
        }

        let webview = unsafe { controller.CoreWebView2()? };
        unsafe {
            if let Ok(settings) = webview.Settings() {
                let _ = settings.SetAreDefaultContextMenusEnabled(false);
                let _ = settings.SetAreDevToolsEnabled(false);
            }
        }

        Ok(Self {
            window,
            controller,
            webview,
            width,
            height,
        })
    }

    /// One blocking CDP round-trip.
    fn cdp(&self, method: &str, params: &str) -> Result<String> {
        let (tx, rx) = mpsc::channel::<String>();
        let method_wide = wide(method);
        let params_wide = wide(params);
        let webview = self.webview.clone();

        CallDevToolsProtocolMethodCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                webview
                    .CallDevToolsProtocolMethod(
                        PCWSTR::from_raw(method_wide.as_ptr()),
                        PCWSTR::from_raw(params_wide.as_ptr()),
                        &handler,
                    )
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |error_code, json| {
                error_code?;
                let _ = tx.send(json);
                Ok(())
            }),
        )
        .with_context(|| format!("CDP call {method}"))?;

        Ok(rx.recv().context("CDP response channel closed")?)
    }

    /// Evaluate a JS expression, optionally awaiting a returned Promise.
    fn evaluate_js(&self, expression: &str, await_promise: bool) -> Result<String> {
        let params = format!(
            r#"{{"expression":{},"awaitPromise":{},"returnByValue":true}}"#,
            json_string(expression),
            await_promise
        );
        self.cdp("Runtime.evaluate", &params)
    }
}

impl CaptureBackend for SystemWebViewBackend {
    fn load(&mut self, url: &str) -> Result<()> {
        // Force an exact CSS viewport so CDP screenshots match the requested
        // dimensions. Without this, WebView2 adds ~1px from window chrome and
        // produces odd-sized frames that image2pipe cannot encode.
        let metrics = format!(
            r#"{{"width":{},"height":{},"deviceScaleFactor":1,"mobile":false}}"#,
            self.width, self.height
        );
        self.cdp("Emulation.setDeviceMetricsOverride", &metrics)?;

        let (tx, rx) = mpsc::channel();
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_s, _a| {
            let _ = tx.send(());
            Ok(())
        }));
        let mut token = 0;
        unsafe {
            self.webview
                .add_NavigationCompleted(&handler, &mut token)
                .context("subscribing to NavigationCompleted")?;
            let url_wide = wide(url);
            self.webview
                .Navigate(PCWSTR::from_raw(url_wide.as_ptr()))
                .with_context(|| format!("navigating to {url}"))?;
            webview2_com::wait_with_pump(rx).context("waiting for page load")?;
            let _ = self.webview.remove_NavigationCompleted(token);
        }
        Ok(())
    }

    fn wait_ready(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let out = self.evaluate_js(ready_script(), false)?;
            if out.contains("true") {
                return Ok(());
            }
            if Instant::now() >= deadline {
                anyhow::bail!("timelines not registered within {:?}", timeout);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn capture_frame(&mut self, _frame: u32, seconds: f64) -> Result<FrameBytes> {
        // awaitPromise is the paint barrier: the seek script resolves after two rAFs.
        {
            let _t = vidrender_common::profile::Timer::new("seek(evaluate rAF)");
            self.evaluate_js(&seek_script(seconds), true)
                .with_context(|| format!("seeking to {seconds}s"))?;
        }

        // JPEG q80 is the default: PNG encoding at 1920x1080 dominated frame
        // time on WebView2 (~362ms/frame vs ~60ms for JPEG), and the image2pipe
        // encoder accepts JPEG directly. Set VIDRENDER_SHOT_FORMAT=png for the
        // lossless path.
        let jpeg = std::env::var("VIDRENDER_SHOT_FORMAT").as_deref() != Ok("png");
        let params = if jpeg {
            r#"{"format":"jpeg","quality":80,"captureBeyondViewport":false}"#
        } else {
            r#"{"format":"png","captureBeyondViewport":false}"#
        };
        let response = {
            let _t = vidrender_common::profile::Timer::new("screenshot(CDP)");
            self.cdp("Page.captureScreenshot", params)?
        };
        let payload = extract_data_field(&response)?;
        let bytes = {
            let _t = vidrender_common::profile::Timer::new("base64 decode");
            base64_decode(payload)?
        };
        Ok(if jpeg { FrameBytes::Jpeg(bytes) } else { FrameBytes::Png(bytes) })
    }

    fn evaluate(&mut self, script: &str) -> Result<()> {
        self.evaluate_js(script, true)?;
        Ok(())
    }

    fn shutdown(self) -> Result<()> {
        unsafe {
            let _ = self.controller.Close();
            let _ = DestroyWindow(self.window);
        }
        Ok(())
    }
}

fn create_environment() -> Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(|handler| unsafe {
            CreateCoreWebView2Environment(&handler).map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, environment| {
            error_code?;
            let _ = tx.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    )
    .context("starting WebView2 environment")?;

    rx.recv()
        .context("environment channel closed")?
        .map_err(|e| anyhow!("{e}"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn extract_data_field(json: &str) -> Result<&str> {
    const KEY: &str = "\"data\":\"";
    let start = json
        .find(KEY)
        .with_context(|| format!("CDP response had no {KEY}: {json}"))?
        + KEY.len();
    let rest = &json[start..];
    let end = rest.find('"').context("screenshot payload unterminated")?;
    Ok(&rest[..end])
}

fn base64_decode(input: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(input)
        .context("decoding CDP screenshot payload")
}
