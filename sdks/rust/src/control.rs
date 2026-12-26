//! Browser control via CDP — gated behind the default `control` feature.
//!
//! Connects [`chromiumoxide`](https://docs.rs/chromiumoxide) to the engine's
//! remote-debugging endpoint, mirroring the patchright attachment in the
//! Python/Node SDKs. [`ShardX::session`](crate::ShardX::session) returns a
//! [`Session`] that owns both the driven browser and the engine process.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_tungstenite::tokio::{connect_async, ConnectStream};
use async_tungstenite::tungstenite::Message;
use async_tungstenite::WebSocketStream;
use chromiumoxide::{Browser as CdpBrowser, Page};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::browser::BrowserSession;

/// A launched ShardX engine with a connected CDP client.
///
/// Drive it through [`Session::browser`] / [`Session::new_page`], then call
/// [`Session::close`] to disconnect and stop the engine.
pub struct Session {
    /// The connected chromiumoxide browser.
    pub browser: CdpBrowser,
    /// The underlying engine process + launch decisions.
    pub engine: BrowserSession,
    handler: JoinHandle<()>,
}

impl Session {
    pub(crate) async fn connect(mut engine: BrowserSession) -> Result<Self> {
        let ws = engine
            .cdp_url
            .clone()
            .ok_or_else(|| anyhow!("CDP endpoint unavailable — launch with cdp = true"))?;
        let (browser, mut handler) = match CdpBrowser::connect(ws).await {
            Ok(c) => c,
            Err(e) => {
                // Closed as a session is, not killed on drop: a browser left running keeps the profile.
                let _ = engine.stop().await;
                return Err(e.into());
            }
        };
        // The handler future must be polled for CDP traffic to flow.
        let handler = tokio::spawn(async move { while handler.next().await.is_some() {} });
        Ok(Self {
            browser,
            engine,
            handler,
        })
    }

    /// The browser-level CDP websocket URL.
    pub fn cdp_url(&self) -> Option<&str> {
        self.engine.cdp_url.as_deref()
    }

    /// Open a new tab navigated to `url`.
    pub async fn new_page(&self, url: &str) -> Result<Page> {
        Ok(self.browser.new_page(url).await?)
    }

    /// Disconnect the CDP client and stop the engine process. Idempotent-ish:
    /// consumes `self`.
    pub async fn close(mut self) -> Result<()> {
        let _ = self.browser.close().await;
        self.handler.abort();
        self.engine.stop().await?;
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.handler.abort();
    }
}

const STEALTH_CDP_TIMEOUT: Duration = Duration::from_secs(30);

/// Load milestone to wait for in [`StealthCdp::wait_for_load_until`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitUntil {
    /// Wait for `Page.loadEventFired`, top-frame `Page.frameStoppedLoading`, or
    /// top-frame `Page.lifecycleEvent` (`load` / `networkAlmostIdle` / `networkIdle`).
    Load,
    /// Wait for `Page.domContentEventFired` or top-frame `Page.lifecycleEvent` (`DOMContentLoaded`).
    DomContentLoaded,
}

#[derive(Debug, Default)]
struct PageLoadState {
    top_frame_id: Option<String>,
    loader_id: Option<String>,
    loading: bool,
    dom_content_loaded: bool,
    load_fired: bool,
    saw_event: bool,
}

impl PageLoadState {
    fn is_top_frame(&self, frame_id: Option<&str>) -> bool {
        match (self.top_frame_id.as_deref(), frame_id) {
            (Some(top), Some(id)) => top == id,
            _ => true,
        }
    }

    fn reset_for_navigation(&mut self) {
        self.loading = true;
        self.dom_content_loaded = false;
        self.load_fired = false;
    }

    fn is_satisfied(&self, wait_until: WaitUntil) -> bool {
        if !self.saw_event {
            return false;
        }
        match wait_until {
            WaitUntil::DomContentLoaded => self.dom_content_loaded,
            WaitUntil::Load => self.load_fired && !self.loading,
        }
    }

    fn apply_event(&mut self, msg: &Value, expected_session: Option<&str>) {
        if let (Some(exp), Some(sid)) = (expected_session, msg.get("sessionId").and_then(|v| v.as_str())) {
            if sid != exp {
                return;
            }
        }
        let Some(method) = msg.get("method").and_then(|v| v.as_str()) else {
            return;
        };
        let params = msg.get("params").unwrap_or(&Value::Null);
        match method {
            "Page.frameStartedLoading" => {
                let fid = params.get("frameId").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                if !self.is_top_frame(fid) {
                    return;
                }
                if self.top_frame_id.is_none() {
                    self.top_frame_id = fid.map(str::to_string);
                }
                self.loading = true;
                self.dom_content_loaded = false;
                self.load_fired = false;
                self.saw_event = true;
            }
            "Page.frameNavigated" => {
                let Some(frame) = params.get("frame") else { return };
                if frame.get("parentId").is_some_and(|v| !v.is_null()) {
                    return;
                }
                if let Some(id) = frame.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    self.top_frame_id = Some(id.to_string());
                }
                let new_loader = frame
                    .get("loaderId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if new_loader.is_some() && new_loader != self.loader_id {
                    self.loader_id = new_loader;
                    self.loading = true;
                    self.dom_content_loaded = false;
                    self.load_fired = false;
                }
                self.saw_event = true;
            }
            "Page.domContentEventFired" => {
                self.dom_content_loaded = true;
                self.saw_event = true;
            }
            "Page.loadEventFired" => {
                self.dom_content_loaded = true;
                self.load_fired = true;
                self.loading = false;
                self.saw_event = true;
            }
            "Page.frameStoppedLoading" => {
                let fid = params.get("frameId").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                if !self.is_top_frame(fid) {
                    return;
                }
                self.loading = false;
                self.load_fired = true;
                self.saw_event = true;
            }
            "Page.lifecycleEvent" => {
                let fid = params.get("frameId").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                if !self.is_top_frame(fid) {
                    return;
                }
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let loader = params
                    .get("loaderId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                match name {
                    "init" => {
                        if self.top_frame_id.is_none() {
                            self.top_frame_id = fid.map(str::to_string);
                        }
                        if loader.is_some() && loader != self.loader_id {
                            self.loader_id = loader;
                            self.loading = true;
                            self.dom_content_loaded = false;
                            self.load_fired = false;
                        } else if !self.load_fired {
                            self.loading = true;
                        }
                        self.saw_event = true;
                    }
                    "DOMContentLoaded" => {
                        if self.loader_id.is_none() && loader.is_some() {
                            self.loader_id = loader;
                        }
                        self.dom_content_loaded = true;
                        self.saw_event = true;
                    }
                    "load" | "networkAlmostIdle" | "networkIdle" => {
                        if self.loader_id.is_none() && loader.is_some() {
                            self.loader_id = loader;
                        }
                        self.dom_content_loaded = true;
                        self.load_fired = true;
                        self.loading = false;
                        self.saw_event = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

struct StealthState {
    ws: WebSocketStream<ConnectStream>,
    next_id: u64,
    page_load: PageLoadState,
}

/// Minimal stealth CDP client that enables ONLY `Page` persistently — never
/// `Runtime.enable`, `Network.enable`, `Performance.enable`, `Log.enable`, or
/// `Target.setAutoAttach(waitForDebuggerOnStart: true)`.
///
/// `DOM.enable` (`InspectorDOMAgent`) is NEVER held open persistently across
/// idle browsing because leaving it active slows DOM mutations 2.5x–5x (flagged
/// by `anti.bot` `st-aut = 90`). Single `DOM.*` calls via [`StealthCdp::send`]
/// and multi-step blocks via [`StealthCdp::with_dom`] enable `DOM` only for the
/// duration of the query and immediately call `DOM.disable` on completion or
/// error, restoring the ~0.5 ms baseline.
pub struct StealthCdp {
    state: Mutex<StealthState>,
    session_id: Option<String>,
    closed: AtomicBool,
    dom_depth: AtomicUsize,
    manual_dom_enabled: AtomicBool,
    needs_dom_disable: AtomicBool,
}

/// Decrements `dom_depth` on drop; if a `with_dom` future is cancelled or
/// panics before `exit_dom` runs, marks `needs_dom_disable` so the next CDP
/// call immediately disables `InspectorDOMAgent`.
struct DomDepthGuard<'a> {
    cdp: &'a StealthCdp,
    active: bool,
}

impl Drop for DomDepthGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let prev = self.cdp.dom_depth.fetch_sub(1, Ordering::AcqRel);
            if prev == 1 && !self.cdp.manual_dom_enabled.load(Ordering::Acquire) {
                self.cdp.needs_dom_disable.store(true, Ordering::Release);
            }
        }
    }
}

impl StealthCdp {
    /// Connect to a browser-level (`/devtools/browser/...`) or page-level
    /// (`/devtools/page/...`) CDP WebSocket URL and enable only `Page`
    /// persistently (`DOM` is enabled strictly on demand and disabled right after).
    pub async fn connect(cdp_url: &str) -> Result<Self> {
        let (ws, _) = connect_async(cdp_url)
            .await
            .map_err(|e| anyhow!("connect stealth CDP {cdp_url}: {e}"))?;
        let mut state = StealthState {
            ws,
            next_id: 0,
            page_load: PageLoadState::default(),
        };

        let session_id = if cdp_url.contains("/devtools/browser/") {
            let targets = raw_send(&mut state, None, None, "Target.getTargets", json!({}), STEALTH_CDP_TIMEOUT).await?;
            let existing = targets
                .get("targetInfos")
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
                        .and_then(|t| t.get("targetId").and_then(|v| v.as_str()))
                        .map(String::from)
                });
            let target_id = match existing {
                Some(id) => id,
                None => {
                    let created = raw_send(
                        &mut state,
                        None,
                        None,
                        "Target.createTarget",
                        json!({ "url": "about:blank" }),
                        STEALTH_CDP_TIMEOUT,
                    )
                    .await?;
                    created
                        .get("targetId")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("Target.createTarget returned no targetId"))?
                        .to_string()
                }
            };
            let attached = raw_send(
                &mut state,
                None,
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                STEALTH_CDP_TIMEOUT,
            )
            .await?;
            let sid = attached
                .get("sessionId")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Target.attachToTarget returned no sessionId"))?
                .to_string();
            Some(sid)
        } else {
            None
        };

        // Enable ONLY Page persistently — never Runtime.enable, Network.enable,
        // or persistent DOM.enable (which adds 2.5x–5x DOM mutation overhead).
        raw_send(
            &mut state,
            session_id.as_deref(),
            session_id.as_deref(),
            "Page.enable",
            json!({}),
            STEALTH_CDP_TIMEOUT,
        )
        .await?;

        Ok(Self {
            state: Mutex::new(state),
            session_id,
            closed: AtomicBool::new(false),
            dom_depth: AtomicUsize::new(0),
            manual_dom_enabled: AtomicBool::new(false),
            needs_dom_disable: AtomicBool::new(false),
        })
    }

    /// The attached flattened target session id, when connected via a browser endpoint.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Whether the underlying CDP WebSocket has been closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Navigate the active page to `url` via `Page.navigate`.
    pub async fn navigate(&self, url: &str) -> Result<Value> {
        self.send("Page.navigate", json!({ "url": url })).await
    }

    /// Wait for top-frame page load readiness using purely `Page.*` events
    /// (zero `Runtime.enable` / `Runtime.evaluate`).
    pub async fn wait_for_load(&self, timeout: Option<Duration>) -> Result<()> {
        self.wait_for_load_until(WaitUntil::Load, timeout).await
    }

    /// Wait for the specified top-frame load milestone (`Load` or `DomContentLoaded`)
    /// using purely `Page.*` events (zero `Runtime.enable`).
    pub async fn wait_for_load_until(
        &self,
        wait_until: WaitUntil,
        timeout: Option<Duration>,
    ) -> Result<()> {
        if self.is_closed() {
            return Err(anyhow!("CDP wait_for_load failed: socket is closed"));
        }
        let mut state = self.state.lock().await;
        if self.is_closed() {
            return Err(anyhow!("CDP wait_for_load failed: socket is closed"));
        }
        if state.page_load.is_satisfied(wait_until) {
            return Ok(());
        }
        let dur = timeout.unwrap_or(STEALTH_CDP_TIMEOUT);
        let expected_sid = self.session_id.as_deref();
        tokio::time::timeout(dur, async {
            while let Some(frame) = state.ws.next().await {
                let frame = match frame {
                    Ok(f) => f,
                    Err(e) => {
                        self.closed.store(true, Ordering::Release);
                        return Err(anyhow!("CDP wait_for_load recv: {e}"));
                    }
                };
                match frame {
                    Message::Text(txt) => {
                        let v: Value = match serde_json::from_str(&txt) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        if v.get("id").is_none() {
                            state.page_load.apply_event(&v, expected_sid);
                            if state.page_load.is_satisfied(wait_until) {
                                return Ok(());
                            }
                        }
                    }
                    Message::Ping(data) => {
                        let _ = state.ws.send(Message::Pong(data)).await;
                    }
                    Message::Close(_) => {
                        self.closed.store(true, Ordering::Release);
                        return Err(anyhow!("CDP socket closed while waiting for load"));
                    }
                    _ => {}
                }
            }
            self.closed.store(true, Ordering::Release);
            Err(anyhow!("CDP stream ended while waiting for load"))
        })
        .await
        .map_err(|_| anyhow!("CDP wait_for_load ({wait_until:?}) timed out"))?
    }

    /// Run `op` inside a scoped `DOM.enable` -> `op` -> `DOM.disable` block so
    /// multi-step DOM queries (`DOM.getDocument` -> `DOM.querySelector` ->
    /// `DOM.getBoxModel`) share valid `nodeId`s while always disabling `DOM`
    /// afterwards (even if `op` returns an error or is cancelled).
    pub async fn with_dom<T, Fut>(&self, op: Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        if self.is_closed() {
            return Err(anyhow!("CDP with_dom failed: socket is closed"));
        }
        let prev = self.dom_depth.fetch_add(1, Ordering::AcqRel);
        let mut guard = DomDepthGuard { cdp: self, active: true };
        if prev == 0 && !self.manual_dom_enabled.load(Ordering::Acquire) {
            let mut state = self.state.lock().await;
            if self.is_closed() {
                guard.active = false;
                self.dom_depth.fetch_sub(1, Ordering::AcqRel);
                return Err(anyhow!("CDP DOM.enable failed: socket is closed"));
            }
            self.needs_dom_disable.store(false, Ordering::Release);
            if let Err(e) = raw_send_guarded(
                &mut state,
                &self.closed,
                self.session_id.as_deref(),
                self.session_id.as_deref(),
                "DOM.enable",
                json!({}),
                STEALTH_CDP_TIMEOUT,
            )
            .await
            {
                // DOM.enable itself failed; decrement cleanly without flagging needs_dom_disable.
                guard.active = false;
                self.dom_depth.fetch_sub(1, Ordering::AcqRel);
                return Err(e);
            }
        }
        let res = op.await;
        guard.active = false;
        let remaining = self.dom_depth.fetch_sub(1, Ordering::AcqRel) - 1;
        if remaining == 0 && !self.manual_dom_enabled.load(Ordering::Acquire) && !self.is_closed() {
            let mut state = self.state.lock().await;
            if !self.is_closed() {
                self.needs_dom_disable.store(false, Ordering::Release);
                let _ = raw_send_guarded(
                    &mut state,
                    &self.closed,
                    self.session_id.as_deref(),
                    self.session_id.as_deref(),
                    "DOM.disable",
                    json!({}),
                    STEALTH_CDP_TIMEOUT,
                )
                .await;
            }
        }
        res
    }

    /// Send an arbitrary CDP command and await its `result` payload.
    /// Browser-level `Browser.*` and `Target.*` commands omit `sessionId`;
    /// page-level commands (including `Page.*`, `DOM.*`, `Motion.*`) include it.
    ///
    /// Single `DOM.*` commands outside [`StealthCdp::with_dom`] are
    /// automatically wrapped in `DOM.enable` -> command -> `DOM.disable` so
    /// `InspectorDOMAgent` is never left active.
    pub async fn send(&self, method: &str, params: Value) -> Result<Value> {
        if self.is_closed() {
            return Err(anyhow!("CDP {method} failed: socket is closed"));
        }
        let sid = if method.starts_with("Browser.") || method.starts_with("Target.") {
            None
        } else {
            self.session_id.as_deref()
        };
        let expected_sid = self.session_id.as_deref();
        let mut state = self.state.lock().await;
        if self.is_closed() {
            return Err(anyhow!("CDP {method} failed: socket is closed"));
        }
        if self.needs_dom_disable.swap(false, Ordering::AcqRel)
            && self.dom_depth.load(Ordering::Acquire) == 0
            && !self.manual_dom_enabled.load(Ordering::Acquire)
        {
            let _ = raw_send_guarded(
                &mut state,
                &self.closed,
                self.session_id.as_deref(),
                expected_sid,
                "DOM.disable",
                json!({}),
                STEALTH_CDP_TIMEOUT,
            )
            .await;
            if self.is_closed() {
                return Err(anyhow!("CDP {method} failed: socket is closed"));
            }
        }
        if method == "DOM.enable" {
            let res = raw_send_guarded(&mut state, &self.closed, sid, expected_sid, method, params, STEALTH_CDP_TIMEOUT).await?;
            self.manual_dom_enabled.store(true, Ordering::Release);
            return Ok(res);
        }
        if method == "DOM.disable" {
            self.manual_dom_enabled.store(false, Ordering::Release);
            return raw_send_guarded(&mut state, &self.closed, sid, expected_sid, method, params, STEALTH_CDP_TIMEOUT).await;
        }
        if method.starts_with("DOM.")
            && self.dom_depth.load(Ordering::Acquire) == 0
            && !self.manual_dom_enabled.load(Ordering::Acquire)
        {
            raw_send_guarded(&mut state, &self.closed, sid, expected_sid, "DOM.enable", json!({}), STEALTH_CDP_TIMEOUT).await?;
            let res = raw_send_guarded(&mut state, &self.closed, sid, expected_sid, method, params, STEALTH_CDP_TIMEOUT).await;
            if !self.is_closed() {
                let _ = raw_send_guarded(&mut state, &self.closed, sid, expected_sid, "DOM.disable", json!({}), STEALTH_CDP_TIMEOUT).await;
            }
            return res;
        }
        raw_send_guarded(&mut state, &self.closed, sid, expected_sid, method, params, STEALTH_CDP_TIMEOUT).await
    }

    /// Request `Browser.close` (best-effort) and close the underlying WebSocket.
    pub async fn close(self) -> Result<()> {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let mut state = self.state.lock().await;
            let _ = raw_send(&mut state, None, self.session_id.as_deref(), "Browser.close", json!({}), Duration::from_secs(2)).await;
            let _ = state.ws.close(None).await;
        }
        Ok(())
    }
}

async fn raw_send_guarded(
    state: &mut StealthState,
    closed: &AtomicBool,
    session_id: Option<&str>,
    expected_session: Option<&str>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    if closed.load(Ordering::Acquire) {
        return Err(anyhow!("CDP {method} failed: socket is closed"));
    }
    match raw_send_inner(state, Some(closed), session_id, expected_session, method, params, timeout).await {
        Ok(v) => Ok(v),
        Err(e) => Err(e),
    }
}

async fn raw_send(
    state: &mut StealthState,
    session_id: Option<&str>,
    expected_session: Option<&str>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    raw_send_inner(state, None, session_id, expected_session, method, params, timeout).await
}

async fn raw_send_inner(
    state: &mut StealthState,
    closed: Option<&AtomicBool>,
    session_id: Option<&str>,
    expected_session: Option<&str>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    if method == "Page.navigate" {
        state.page_load.reset_for_navigation();
    }
    state.next_id += 1;
    let id = state.next_id;
    let mut payload = json!({
        "id": id,
        "method": method,
        "params": params,
    });
    if let Some(sid) = session_id {
        payload["sessionId"] = Value::String(sid.to_string());
    }
    if let Err(e) = state.ws.send(Message::Text(payload.to_string())).await {
        if let Some(flag) = closed {
            flag.store(true, Ordering::Release);
        }
        return Err(anyhow!("CDP send {method}: {e}"));
    }

    tokio::time::timeout(timeout, async {
        while let Some(frame) = state.ws.next().await {
            let frame = match frame {
                Ok(f) => f,
                Err(e) => {
                    if let Some(flag) = closed {
                        flag.store(true, Ordering::Release);
                    }
                    return Err(anyhow!("CDP recv {method}: {e}"));
                }
            };
            match frame {
                Message::Text(txt) => {
                    let v: Value = serde_json::from_str(&txt)
                        .map_err(|e| anyhow!("CDP parse {method}: {e}"))?;
                    if v.get("id").and_then(|x| x.as_u64()) != Some(id) {
                        if v.get("id").is_none() {
                            state.page_load.apply_event(&v, expected_session);
                        }
                        continue;
                    }
                    if let Some(err) = v.get("error") {
                        return Err(anyhow!("CDP {method} error: {err}"));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                }
                Message::Ping(data) => {
                    let _ = state.ws.send(Message::Pong(data)).await;
                }
                Message::Close(_) => {
                    if let Some(flag) = closed {
                        flag.store(true, Ordering::Release);
                    }
                    return Err(anyhow!("CDP socket closed while waiting for {method}"));
                }
                _ => {}
            }
        }
        if let Some(flag) = closed {
            flag.store(true, Ordering::Release);
        }
        Err(anyhow!("CDP stream ended while waiting for {method}"))
    })
    .await
    .map_err(|_| anyhow!("CDP {method} timed out"))?
}

#[cfg(test)]
mod stealth_cdp_tests {
    use super::{StealthCdp, WaitUntil};
    use async_tungstenite::tokio::accept_async;
    use async_tungstenite::tungstenite::Message;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use std::time::Duration;

    async fn mock_cdp_server(
        path_is_browser: bool,
    ) -> (String, tokio::task::JoinHandle<Vec<(String, Option<String>)>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = if path_is_browser {
            "/devtools/browser/test"
        } else {
            "/devtools/page/test"
        };
        let url = format!("ws://127.0.0.1:{port}{path}");
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let mut seen = Vec::new();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(txt) = msg else { continue };
                let req: Value = serde_json::from_str(&txt).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                let sid = req.get("sessionId").and_then(|v| v.as_str()).map(String::from);
                seen.push((method.clone(), sid));

                // Interleave an async CDP event before replying to verify event skipping.
                let _ = ws
                    .send(Message::Text(
                        json!({ "method": "Page.frameStartedLoading", "params": { "frameId": "F1" } }).to_string(),
                    ))
                    .await;

                let resp = match method.as_str() {
                    "Target.getTargets" => json!({
                        "id": id,
                        "result": { "targetInfos": [{ "targetId": "T1", "type": "page" }] }
                    }),
                    "Target.attachToTarget" => json!({
                        "id": id,
                        "result": { "sessionId": "S1" }
                    }),
                    "Page.navigate" => json!({
                        "id": id,
                        "result": { "frameId": "F1", "loaderId": "L1" }
                    }),
                    "DOM.getDocument" => json!({
                        "id": id,
                        "result": { "root": { "nodeId": 1 } }
                    }),
                    "Browser.close" => {
                        let _ = ws.send(Message::Text(json!({ "id": id, "result": {} }).to_string())).await;
                        break;
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                let _ = ws.send(Message::Text(resp.to_string())).await;
            }
            seen
        });
        (url, handle)
    }

    #[tokio::test]
    async fn browser_endpoint_enables_only_page_persistently_and_scopes_dom() {
        let (url, srv) = mock_cdp_server(true).await;
        let cdp = StealthCdp::connect(&url).await.unwrap();
        assert_eq!(cdp.session_id(), Some("S1"));
        let nav = cdp.navigate("https://example.com").await.unwrap();
        assert_eq!(nav["frameId"], "F1");
        let doc = cdp.send("DOM.getDocument", json!({})).await.unwrap();
        assert_eq!(doc["root"]["nodeId"], 1);
        cdp.close().await.unwrap();

        let seen = srv.await.unwrap();
        let methods: Vec<&str> = seen.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            methods,
            vec![
                "Target.getTargets",
                "Target.attachToTarget",
                "Page.enable",
                "Page.navigate",
                "DOM.enable",
                "DOM.getDocument",
                "DOM.disable",
                "Browser.close",
            ]
        );
        assert!(!methods.contains(&"Runtime.enable"));
        assert!(!methods.contains(&"Network.enable"));
        assert!(!methods.contains(&"Performance.enable"));
        assert!(!methods.contains(&"Log.enable"));
        assert_eq!(seen[2].1.as_deref(), Some("S1"));
        assert_eq!(seen[3].1.as_deref(), Some("S1"));
        assert_eq!(seen[4].1.as_deref(), Some("S1"));
        assert_eq!(seen[5].1.as_deref(), Some("S1"));
        assert_eq!(seen[6].1.as_deref(), Some("S1"));
        assert_eq!(seen[7].1, None, "Browser.close goes without sessionId");
    }

    #[tokio::test]
    async fn page_endpoint_enables_only_page_on_connect_and_disables_dom_on_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("ws://127.0.0.1:{port}/devtools/page/test");
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let mut seen = Vec::new();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(txt) = msg else { continue };
                let req: Value = serde_json::from_str(&txt).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                let sid = req.get("sessionId").and_then(|v| v.as_str()).map(String::from);
                seen.push((method.clone(), sid));
                let resp = match method.as_str() {
                    "DOM.querySelector" => json!({ "id": id, "error": { "code": -32000, "message": "boom" } }),
                    "DOM.getDocument" => json!({ "id": id, "result": { "root": { "nodeId": 1 } } }),
                    "Browser.close" => {
                        let _ = ws.send(Message::Text(json!({ "id": id, "result": {} }).to_string())).await;
                        break;
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                let _ = ws.send(Message::Text(resp.to_string())).await;
            }
            seen
        });

        let cdp = StealthCdp::connect(&url).await.unwrap();
        assert_eq!(cdp.session_id(), None);
        cdp.navigate("https://example.com").await.unwrap();
        assert!(cdp.send("DOM.querySelector", json!({ "nodeId": 1, "selector": "#x" })).await.is_err());

        // with_dom batches multiple DOM calls and still calls DOM.disable when the second call errors.
        let err = cdp
            .with_dom(async {
                let doc = cdp.send("DOM.getDocument", json!({})).await?;
                assert_eq!(doc["root"]["nodeId"], 1);
                cdp.send("DOM.querySelector", json!({ "nodeId": 1, "selector": "#x" })).await
            })
            .await;
        assert!(err.is_err());
        cdp.close().await.unwrap();

        let seen = srv.await.unwrap();
        let methods: Vec<&str> = seen.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            methods,
            vec![
                "Page.enable",
                "Page.navigate",
                "DOM.enable",
                "DOM.querySelector",
                "DOM.disable",
                "DOM.enable",
                "DOM.getDocument",
                "DOM.querySelector",
                "DOM.disable",
                "Browser.close",
            ]
        );
        assert!(seen.iter().all(|(_, sid)| sid.is_none()));
    }

    #[tokio::test]
    async fn closed_guard_and_wait_for_load_use_page_events_only() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("ws://127.0.0.1:{port}/devtools/page/load");
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let mut seen = Vec::new();
            let mut nav_count = 0u32;
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(txt) = msg else { continue };
                let req: Value = serde_json::from_str(&txt).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                seen.push(method.clone());
                if method == "Page.navigate" {
                    nav_count += 1;
                    if nav_count == 1 {
                        // Fast load: events arrive before Page.navigate reply.
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.frameStartedLoading", "params": { "frameId": "TOP" } }).to_string(),
                            ))
                            .await;
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.domContentEventFired", "params": { "timestamp": 1 } }).to_string(),
                            ))
                            .await;
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.loadEventFired", "params": { "timestamp": 2 } }).to_string(),
                            ))
                            .await;
                        let _ = ws
                            .send(Message::Text(
                                json!({ "id": id, "result": { "frameId": "TOP", "loaderId": "L1" } }).to_string(),
                            ))
                            .await;
                    } else if nav_count == 2 {
                        let _ = ws
                            .send(Message::Text(
                                json!({ "id": id, "result": { "frameId": "TOP", "loaderId": "L2" } }).to_string(),
                            ))
                            .await;
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        // Subframe stop must not satisfy top-frame wait_for_load.
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.frameStartedLoading", "params": { "frameId": "SUB" } }).to_string(),
                            ))
                            .await;
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.frameStoppedLoading", "params": { "frameId": "SUB" } }).to_string(),
                            ))
                            .await;
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.domContentEventFired", "params": { "timestamp": 3 } }).to_string(),
                            ))
                            .await;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        let _ = ws
                            .send(Message::Text(
                                json!({ "method": "Page.loadEventFired", "params": { "timestamp": 4 } }).to_string(),
                            ))
                            .await;
                    } else {
                        let _ = ws
                            .send(Message::Text(
                                json!({ "id": id, "result": { "frameId": "TOP", "loaderId": "L3" } }).to_string(),
                            ))
                            .await;
                    }
                    continue;
                }
                if method == "Page.reload" {
                    // Simulate peer dropping connection mid-call.
                    let _ = ws.close(None).await;
                    break;
                }
                let _ = ws
                    .send(Message::Text(json!({ "id": id, "result": {} }).to_string()))
                    .await;
            }
            seen
        });

        let cdp = StealthCdp::connect(&url).await.unwrap();
        assert!(!cdp.is_closed());
        cdp.navigate("https://first.test").await.unwrap();
        cdp.wait_for_load(Some(Duration::from_millis(500))).await.unwrap();

        cdp.navigate("https://second.test").await.unwrap();
        cdp.wait_for_load_until(WaitUntil::DomContentLoaded, Some(Duration::from_millis(500)))
            .await
            .unwrap();
        cdp.wait_for_load(Some(Duration::from_millis(500))).await.unwrap();

        cdp.navigate("https://stalled.test").await.unwrap();
        let timeout_err = cdp
            .wait_for_load(Some(Duration::from_millis(60)))
            .await
            .unwrap_err();
        assert!(timeout_err.to_string().contains("timed out"), "{timeout_err}");

        assert!(cdp.send("Page.reload", json!({})).await.is_err());
        assert!(cdp.is_closed());
        let closed_err = cdp.navigate("https://after-close.test").await.unwrap_err();
        assert!(closed_err.to_string().contains("socket is closed"), "{closed_err}");
        let wait_err = cdp.wait_for_load(Some(Duration::from_millis(50))).await.unwrap_err();
        assert!(wait_err.to_string().contains("socket is closed"), "{wait_err}");
        let dom_err = cdp
            .with_dom(async { Ok::<_, anyhow::Error>(()) })
            .await
            .unwrap_err();
        assert!(dom_err.to_string().contains("socket is closed"), "{dom_err}");

        let seen = srv.await.unwrap();
        assert!(!seen.iter().any(|m| m == "Runtime.enable" || m == "Runtime.evaluate"));
    }
}
