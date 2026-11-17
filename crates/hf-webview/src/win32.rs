//! Windows backend: WebView2 on a hidden off-screen window.
//!
//! Two decisions shape this module:
//!
//! * **No wry, no tao.** They wrap the same COM interfaces but pin their own
//!   event-loop API, and every WebView2 call here is already synchronised by
//!   `wait_for_async_operation` / `wait_with_pump`, which pump the Win32
//!   message queue for us. A blocker-style loop is simpler and has no event
//!   loop to fight.
//! * **CDP for both ends of a frame.** WebView2 exposes `Page.captureScreenshot`
//!   and `Runtime.evaluate` through `CallDevToolsProtocolMethod`, i.e. exactly
//!   the two verbs the capture loop needs. `Runtime.evaluate` with
//!   `awaitPromise: true` also gives us the paint barrier — the seek script
//!   resolves after two animation frames — so there is no timing guesswork.
//!
//! The window lives at (-32000, -32000) and is never seen; it merely has to
//! exist, be shown, and be the size of the composition for the composition to
//! render.

use std::sync::mpsc;

use anyhow::{anyhow, Context, Result};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2Environment, ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Environment,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
};
use windows::core::{E_POINTER, PCWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, ShowWindow, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WS_POPUP,
};

use crate::{base64_decode, extract_data_field, seek_script, Surface};

/// Off-screen origin, chosen so the window cannot overlap any monitor.
const OFFSCREEN: i32 = -32000;

/// A live WebView2 instance plus the window hosting it.
pub struct WebView2Surface {
    window: HWND,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

impl WebView2Surface {
    /// Create the hidden window, boot WebView2, and return a ready surface.
    pub fn open(_url: &str, width: u32, height: u32) -> Result<Self> {
        // Physical pixels must match CSS pixels, or the capture comes back
        // scaled on a high-DPI display.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        // WebView2 requires an STA thread. Already-initialised is fine.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() };

        // A predefined window class avoids registering one: WebView2 only
        // needs *a* valid parent HWND, and STATIC's message handling is enough.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                windows::core::w!("hf render host"),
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
            .context("creating the off-screen host window")?
        };

        // Shown, but entirely off-screen: a hidden window can skip painting.
        unsafe {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }

        let environment = create_environment().context("starting the WebView2 runtime")?;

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
        .context("creating the WebView2 controller")?;
        let controller: ICoreWebView2Controller = rx
            .recv()
            .context("controller channel closed")?
            .map_err(|err| anyhow!("{err}"))?;

        unsafe {
            controller
                .SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                })
                .context("sizing the WebView2 controller")?;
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
        })
    }

    /// One blocking round-trip to the DevTools protocol.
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
                // `ClosureArg for PCWSTR` hands us a `String`, not an Option.
                let _ = tx.send(json);
                Ok(())
            }),
        )
        .with_context(|| format!("CDP call {method}"))?;

        Ok(rx.recv().context("CDP response channel closed")?)
    }
}

impl Surface for WebView2Surface {
    fn load(&mut self, url: &str) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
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
            webview2_com::wait_with_pump(rx).context("waiting for the page to load")?;
            let _ = self.webview.remove_NavigationCompleted(token);
        }
        Ok(())
    }

    fn set_viewport(&mut self, width: u32, height: u32) -> Result<()> {
        unsafe {
            self.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            })?;
        }
        Ok(())
    }

    fn seek(&mut self, seconds: f64) -> Result<()> {
        // `awaitPromise` is what makes this a real barrier: the call returns
        // only once the page has painted the frame at `seconds`.
        let params = format!(
            r#"{{"expression":{},"awaitPromise":true,"returnByValue":true}}"#,
            crate::json_string(&seek_script(seconds))
        );
        self.cdp("Runtime.evaluate", &params)
            .with_context(|| format!("seeking to {seconds}s"))?;
        Ok(())
    }

    fn capture_png(&mut self) -> Result<Vec<u8>> {
        let response = self.cdp(
            "Page.captureScreenshot",
            r#"{"format":"png","captureBeyondViewport":false}"#,
        )?;
        let payload = extract_data_field(&response)?;
        base64_decode(payload)
    }
}

impl Drop for WebView2Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
            let _ = DestroyWindow(self.window);
        }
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
    .context("creating the WebView2 environment")?;

    rx.recv()
        .context("environment channel closed")?
        .map_err(|err| anyhow!("{err}"))
}

/// A NUL-terminated UTF-16 copy of `text`, for PCWSTR parameters.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
