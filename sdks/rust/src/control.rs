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

struct StealthState {
    ws: WebSocketStream<ConnectStream>,
    next_id: u64,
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
        let mut state = StealthState { ws, next_id: 0 };

        let session_id = if cdp_url.contains("/devtools/browser/") {
            let targets = raw_send(&mut state, None, "Target.getTargets", json!({}), STEALTH_CDP_TIMEOUT).await?;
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
        raw_send(&mut state, session_id.as_deref(), "Page.enable", json!({}), STEALTH_CDP_TIMEOUT).await?;

        Ok(Self {
            state: Mutex::new(state),
            session_id,
            dom_depth: AtomicUsize::new(0),
            manual_dom_enabled: AtomicBool::new(false),
            needs_dom_disable: AtomicBool::new(false),
        })
    }

    /// The attached flattened target session id, when connected via a browser endpoint.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Navigate the active page to `url` via `Page.navigate`.
    pub async fn navigate(&self, url: &str) -> Result<Value> {
        self.send("Page.navigate", json!({ "url": url })).await
    }

    /// Run `op` inside a scoped `DOM.enable` -> `op` -> `DOM.disable` block so
    /// multi-step DOM queries (`DOM.getDocument` -> `DOM.querySelector` ->
    /// `DOM.getBoxModel`) share valid `nodeId`s while always disabling `DOM`
    /// afterwards (even if `op` returns an error or is cancelled).
    pub async fn with_dom<T, Fut>(&self, op: Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        let prev = self.dom_depth.fetch_add(1, Ordering::AcqRel);
        let mut guard = DomDepthGuard { cdp: self, active: true };
        if prev == 0 && !self.manual_dom_enabled.load(Ordering::Acquire) {
            let mut state = self.state.lock().await;
            self.needs_dom_disable.store(false, Ordering::Release);
            if let Err(e) = raw_send(
                &mut state,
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
        if remaining == 0 && !self.manual_dom_enabled.load(Ordering::Acquire) {
            let mut state = self.state.lock().await;
            self.needs_dom_disable.store(false, Ordering::Release);
            let _ = raw_send(
                &mut state,
                self.session_id.as_deref(),
                "DOM.disable",
                json!({}),
                STEALTH_CDP_TIMEOUT,
            )
            .await;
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
        let sid = if method.starts_with("Browser.") || method.starts_with("Target.") {
            None
        } else {
            self.session_id.as_deref()
        };
        let mut state = self.state.lock().await;
        if self.needs_dom_disable.swap(false, Ordering::AcqRel)
            && self.dom_depth.load(Ordering::Acquire) == 0
            && !self.manual_dom_enabled.load(Ordering::Acquire)
        {
            let _ = raw_send(
                &mut state,
                self.session_id.as_deref(),
                "DOM.disable",
                json!({}),
                STEALTH_CDP_TIMEOUT,
            )
            .await;
        }
        if method == "DOM.enable" {
            let res = raw_send(&mut state, sid, method, params, STEALTH_CDP_TIMEOUT).await?;
            self.manual_dom_enabled.store(true, Ordering::Release);
            return Ok(res);
        }
        if method == "DOM.disable" {
            self.manual_dom_enabled.store(false, Ordering::Release);
            return raw_send(&mut state, sid, method, params, STEALTH_CDP_TIMEOUT).await;
        }
        if method.starts_with("DOM.")
            && self.dom_depth.load(Ordering::Acquire) == 0
            && !self.manual_dom_enabled.load(Ordering::Acquire)
        {
            raw_send(&mut state, sid, "DOM.enable", json!({}), STEALTH_CDP_TIMEOUT).await?;
            let res = raw_send(&mut state, sid, method, params, STEALTH_CDP_TIMEOUT).await;
            let _ = raw_send(&mut state, sid, "DOM.disable", json!({}), STEALTH_CDP_TIMEOUT).await;
            return res;
        }
        raw_send(&mut state, sid, method, params, STEALTH_CDP_TIMEOUT).await
    }

    /// Request `Browser.close` (best-effort) and close the underlying WebSocket.
    pub async fn close(self) -> Result<()> {
        let mut state = self.state.lock().await;
        let _ = raw_send(&mut state, None, "Browser.close", json!({}), Duration::from_secs(2)).await;
        let _ = state.ws.close(None).await;
        Ok(())
    }
}

async fn raw_send(
    state: &mut StealthState,
    session_id: Option<&str>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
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
    state
        .ws
        .send(Message::Text(payload.to_string()))
        .await
        .map_err(|e| anyhow!("CDP send {method}: {e}"))?;

    tokio::time::timeout(timeout, async {
        while let Some(frame) = state.ws.next().await {
            match frame.map_err(|e| anyhow!("CDP recv {method}: {e}"))? {
                Message::Text(txt) => {
                    let v: Value = serde_json::from_str(&txt)
                        .map_err(|e| anyhow!("CDP parse {method}: {e}"))?;
                    if v.get("id").and_then(|x| x.as_u64()) != Some(id) {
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
                    return Err(anyhow!("CDP socket closed while waiting for {method}"));
                }
                _ => {}
            }
        }
        Err(anyhow!("CDP stream ended while waiting for {method}"))
    })
    .await
    .map_err(|_| anyhow!("CDP {method} timed out"))?
}

#[cfg(test)]
mod stealth_cdp_tests {
    use super::StealthCdp;
    use async_tungstenite::tokio::accept_async;
    use async_tungstenite::tungstenite::Message;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};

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
}
