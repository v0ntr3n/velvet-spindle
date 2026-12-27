//! HTTP client for the ShardBrowser Launcher Zero-CDP Control Plane.
//!
//! Endpoints:
//! - `GET  /profiles/:id/control`
//! - `POST /profiles/:id/input/{move,click,drag,type,key,scroll}`
//! - `POST /profiles/:id/bus/rpc`
//!
//! Available in both default and `--no-default-features` builds (no CDP driver needed).

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

pub const DEFAULT_LAUNCHER_API_URL: &str = "http://127.0.0.1:40325";
pub const DEFAULT_OS_INPUT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_BUS_RPC_TIMEOUT_MS: u64 = 10_000;
pub const MAX_BUS_RPC_TIMEOUT_MS: u64 = 60_000;

/// Live control capabilities reported by `GET /profiles/:id/control`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileControlStatus {
    pub profile_id: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub cdp_enabled: bool,
    pub cdp_ws_url: Option<String>,
    pub bus_connected: bool,
    pub bus_rpc_v2: bool,
    pub os_input_available: bool,
    pub os_input_backend: String,
    pub recommended_mode: String,
}

/// Request body for `POST /profiles/:id/input/move`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsMoveRequest {
    pub x: f64,
    pub y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpr: Option<f64>,
}

impl OsMoveRequest {
    pub fn new(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            ..Default::default()
        }
    }
}

/// Request body for `POST /profiles/:id/input/click`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsClickRequest {
    pub x: f64,
    pub y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub click_count: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpr: Option<f64>,
}

impl OsClickRequest {
    pub fn new(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            ..Default::default()
        }
    }
}

/// Request body for `POST /profiles/:id/input/drag`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsDragRequest {
    pub from_x: f64,
    pub from_y: f64,
    pub to_x: f64,
    pub to_y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpr: Option<f64>,
}

impl OsDragRequest {
    pub fn new(from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> Self {
        Self {
            from_x,
            from_y,
            to_x,
            to_y,
            ..Default::default()
        }
    }
}

/// Request body for `POST /profiles/:id/input/type`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsTypeRequest {
    pub text: String,
}

/// Request body for `POST /profiles/:id/input/key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsKeyRequest {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<Vec<String>>,
}

/// Request body for `POST /profiles/:id/input/scroll`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsScrollRequest {
    pub x: f64,
    pub y: f64,
    pub dx: f64,
    pub dy: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_offset_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpr: Option<f64>,
}

impl OsScrollRequest {
    pub fn new(x: f64, y: f64, dx: f64, dy: f64) -> Self {
        Self {
            x,
            y,
            dx,
            dy,
            ..Default::default()
        }
    }
}

/// Request body for `POST /profiles/:id/bus/rpc`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusRpcRequest {
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

fn ensure_profile_id(profile_id: &str) -> Result<&str> {
    if profile_id.trim().is_empty() {
        bail!("profile_id must be a non-empty string");
    }
    Ok(profile_id)
}

fn ensure_finite(value: f64, name: &str) -> Result<()> {
    if !value.is_finite() {
        bail!("{name} must be a finite number");
    }
    Ok(())
}

fn ensure_opt_finite(value: Option<f64>, name: &str) -> Result<()> {
    if let Some(v) = value {
        ensure_finite(v, name)?;
    }
    Ok(())
}

fn format_error_payload(data: &Value, status: u16) -> String {
    if let Some(err) = data.get("error") {
        if let Some(s) = err.as_str() {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
        if let Some(obj) = err.as_object() {
            let code = obj.get("code").and_then(|c| {
                c.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| c.as_u64().map(|n| n.to_string()))
                    .or_else(|| c.as_i64().map(|n| n.to_string()))
            });
            let msg = obj
                .get("message")
                .and_then(|m| m.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            match (code, msg) {
                (Some(c), Some(m)) => return format!("{c}: {m}"),
                (None, Some(m)) => return m,
                (Some(c), None) => return c,
                (None, None) => {}
            }
        }
    }
    format!("HTTP {status}")
}

/// Async HTTP client for the ShardBrowser Launcher Zero-CDP Control Plane.
#[derive(Clone)]
pub struct OsInputClient {
    base_url: Url,
    token: String,
    timeout: Duration,
    http: reqwest::Client,
}

impl OsInputClient {
    /// Create a new client targeting `base_url` with Bearer `token` and default 30s timeout.
    pub fn new(base_url: impl AsRef<str>, token: impl Into<String>) -> Result<Self> {
        Self::with_timeout(base_url, token, DEFAULT_OS_INPUT_TIMEOUT)
    }

    /// Create a new client with an explicit default HTTP request timeout.
    pub fn with_timeout(
        base_url: impl AsRef<str>,
        token: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self> {
        let trimmed = base_url.as_ref().trim().trim_end_matches('/');
        let parsed = Url::parse(trimmed).with_context(|| format!("invalid base_url: {trimmed}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("base_url must use http or https scheme");
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(timeout)
            .build()
            .context("build OsInputClient HTTP client")?;
        Ok(Self {
            base_url: parsed,
            token: token.into(),
            timeout,
            http,
        })
    }

    /// Query `GET /profiles/:id/control` for a profile's live control capabilities.
    pub async fn control_status(&self, profile_id: &str) -> Result<ProfileControlStatus> {
        let id = ensure_profile_id(profile_id)?;
        let url = self.profile_url(id, &["control"])?;
        let val = self.send_json(reqwest::Method::GET, url, None, self.timeout).await?;
        serde_json::from_value(val).context("decode ProfileControlStatus")
    }

    /// Move the OS cursor to viewport coordinates `(req.x, req.y)`.
    pub async fn move_to(&self, profile_id: &str, req: &OsMoveRequest) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        ensure_finite(req.x, "x")?;
        ensure_finite(req.y, "y")?;
        ensure_opt_finite(req.target_width, "target_width")?;
        ensure_opt_finite(req.viewport_offset_x, "viewport_offset_x")?;
        ensure_opt_finite(req.viewport_offset_y, "viewport_offset_y")?;
        ensure_opt_finite(req.dpr, "dpr")?;
        let url = self.profile_url(id, &["input", "move"])?;
        self.send_json(reqwest::Method::POST, url, Some(serde_json::to_value(req)?), self.timeout)
            .await
    }

    /// Move and click at viewport coordinates `(req.x, req.y)`.
    pub async fn click(&self, profile_id: &str, req: &OsClickRequest) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        ensure_finite(req.x, "x")?;
        ensure_finite(req.y, "y")?;
        if let Some(count) = req.click_count {
            if !(1..=3).contains(&count) {
                bail!("click_count must be 1..=3");
            }
        }
        ensure_opt_finite(req.target_width, "target_width")?;
        ensure_opt_finite(req.viewport_offset_x, "viewport_offset_x")?;
        ensure_opt_finite(req.viewport_offset_y, "viewport_offset_y")?;
        ensure_opt_finite(req.dpr, "dpr")?;
        let url = self.profile_url(id, &["input", "click"])?;
        self.send_json(reqwest::Method::POST, url, Some(serde_json::to_value(req)?), self.timeout)
            .await
    }

    /// Drag from `(req.from_x, req.from_y)` to `(req.to_x, req.to_y)`.
    pub async fn drag(&self, profile_id: &str, req: &OsDragRequest) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        ensure_finite(req.from_x, "from_x")?;
        ensure_finite(req.from_y, "from_y")?;
        ensure_finite(req.to_x, "to_x")?;
        ensure_finite(req.to_y, "to_y")?;
        ensure_opt_finite(req.viewport_offset_x, "viewport_offset_x")?;
        ensure_opt_finite(req.viewport_offset_y, "viewport_offset_y")?;
        ensure_opt_finite(req.dpr, "dpr")?;
        let url = self.profile_url(id, &["input", "drag"])?;
        self.send_json(reqwest::Method::POST, url, Some(serde_json::to_value(req)?), self.timeout)
            .await
    }

    /// Type text into the focused element via native OS input.
    pub async fn type_text(&self, profile_id: &str, text: &str) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        if text.is_empty() {
            bail!("text must be a non-empty string");
        }
        let url = self.profile_url(id, &["input", "type"])?;
        self.send_json(
            reqwest::Method::POST,
            url,
            Some(json!({ "text": text })),
            self.timeout,
        )
        .await
    }

    /// Press a keyboard key (with optional modifier chord) via native OS input.
    pub async fn key(
        &self,
        profile_id: &str,
        key: &str,
        modifiers: Option<&[String]>,
    ) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        if key.trim().is_empty() {
            bail!("key must be a non-empty string");
        }
        let req = OsKeyRequest {
            key: key.to_string(),
            modifiers: modifiers.map(|m| m.to_vec()),
        };
        let url = self.profile_url(id, &["input", "key"])?;
        self.send_json(reqwest::Method::POST, url, Some(serde_json::to_value(req)?), self.timeout)
            .await
    }

    /// Scroll the mouse wheel by `(req.dx, req.dy)` at `(req.x, req.y)`.
    pub async fn scroll(&self, profile_id: &str, req: &OsScrollRequest) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        ensure_finite(req.x, "x")?;
        ensure_finite(req.y, "y")?;
        ensure_finite(req.dx, "dx")?;
        ensure_finite(req.dy, "dy")?;
        ensure_opt_finite(req.viewport_offset_x, "viewport_offset_x")?;
        ensure_opt_finite(req.viewport_offset_y, "viewport_offset_y")?;
        ensure_opt_finite(req.dpr, "dpr")?;
        let url = self.profile_url(id, &["input", "scroll"])?;
        self.send_json(reqwest::Method::POST, url, Some(serde_json::to_value(req)?), self.timeout)
            .await
    }

    /// Invoke `POST /profiles/:id/bus/rpc` and return the RPC `result` value.
    pub async fn bus_rpc(
        &self,
        profile_id: &str,
        method: &str,
        params: Option<Value>,
        tab_id: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Value> {
        let id = ensure_profile_id(profile_id)?;
        let method = method.trim();
        if method.is_empty() {
            bail!("method must be a non-empty string");
        }
        let clamped_ms = timeout_ms.map(|ms| ms.clamp(1, MAX_BUS_RPC_TIMEOUT_MS));
        let req = BusRpcRequest {
            method: method.to_string(),
            params,
            tab_id: tab_id.map(|s| s.to_string()),
            timeout_ms: clamped_ms,
        };
        let url = self.profile_url(id, &["bus", "rpc"])?;
        let http_timeout = self
            .timeout
            .max(Duration::from_millis(clamped_ms.unwrap_or(DEFAULT_BUS_RPC_TIMEOUT_MS) + 5_000));
        let val = self
            .send_json(reqwest::Method::POST, url, Some(serde_json::to_value(req)?), http_timeout)
            .await?;
        if let Some(obj) = val.as_object() {
            if obj.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                return Err(anyhow!(
                    "POST /profiles/{id}/bus/rpc → {}",
                    format_error_payload(&val, 200)
                ));
            }
            if let Some(result) = obj.get("result") {
                return Ok(result.clone());
            }
        }
        Ok(val)
    }

    fn profile_url(&self, profile_id: &str, tail: &[&str]) -> Result<Url> {
        let mut url = self.base_url.clone();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| anyhow!("base_url cannot be a base"))?;
            segs.pop_if_empty();
            segs.push("profiles");
            segs.push(profile_id);
            for part in tail {
                segs.push(part);
            }
        }
        Ok(url)
    }

    async fn send_json(
        &self,
        method: reqwest::Method,
        url: Url,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let path = url.path().to_string();
        let mut req = self
            .http
            .request(method.clone(), url)
            .timeout(timeout)
            .header(reqwest::header::ACCEPT, "application/json");
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        if let Some(payload) = body {
            req = req.json(&payload);
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("{method} {path} → request failed"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .with_context(|| format!("{method} {path} → read body failed"))?;

        let parsed: Option<Value> = if text.is_empty() {
            Some(Value::Null)
        } else {
            serde_json::from_str(&text).ok()
        };

        if !status.is_success() {
            let msg = match &parsed {
                Some(v) => format_error_payload(v, status.as_u16()),
                None => {
                    let snippet: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    let clipped: String = snippet.chars().take(200).collect();
                    if clipped.is_empty() {
                        format!("HTTP {}", status.as_u16())
                    } else {
                        format!("HTTP {}: {clipped}", status.as_u16())
                    }
                }
            };
            bail!("{method} {path} → {msg}");
        }

        parsed.ok_or_else(|| anyhow!("{method} {path} → invalid JSON response (HTTP {})", status.as_u16()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Debug, Clone)]
    struct SeenReq {
        method: String,
        path: String,
        auth: Option<String>,
        body: Option<Value>,
    }

    async fn start_mock_http() -> (String, Arc<Mutex<Vec<SeenReq>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = seen.clone();

        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen_conn = seen_bg.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos;
                        }
                    };
                    let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = hdr_str.split("\r\n");
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let mut content_len = 0usize;
                    let mut auth = None;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case("authorization") {
                                auth = Some(v.trim().to_string());
                            }
                        }
                    }
                    let mut body_bytes = buf[header_end + 4..].to_vec();
                    while body_bytes.len() < content_len {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            break;
                        }
                        body_bytes.extend_from_slice(&tmp[..n]);
                    }
                    body_bytes.truncate(content_len);
                    let body: Option<Value> = if body_bytes.is_empty() {
                        None
                    } else {
                        serde_json::from_slice(&body_bytes).ok()
                    };

                    seen_conn.lock().unwrap().push(SeenReq {
                        method: method.clone(),
                        path: path.clone(),
                        auth,
                        body: body.clone(),
                    });

                    let (status, resp_json) = if method == "GET" && path == "/profiles/prof%201/control" {
                        (
                            "200 OK",
                            json!({
                                "profile_id": "prof 1",
                                "running": true,
                                "pid": 5150,
                                "cdp_enabled": false,
                                "cdp_ws_url": null,
                                "bus_connected": true,
                                "bus_rpc_v2": true,
                                "os_input_available": true,
                                "os_input_backend": "win32",
                                "recommended_mode": "os_input"
                            }),
                        )
                    } else if method == "POST" && path.starts_with("/profiles/prof%201/input/") {
                        ("200 OK", json!({ "ok": true, "duration_ms": 55 }))
                    } else if method == "POST" && path == "/profiles/prof%201/bus/rpc" {
                        if body
                            .as_ref()
                            .and_then(|b| b.get("method"))
                            .and_then(|v| v.as_str())
                            == Some("fail.v1")
                        {
                            (
                                "409 Conflict",
                                json!({
                                    "ok": false,
                                    "error": { "code": "BUS_RPC_UNSUPPORTED", "message": "v1 engine connected" }
                                }),
                            )
                        } else {
                            (
                                "200 OK",
                                json!({
                                    "ok": true,
                                    "result": {
                                        "echoed": body.as_ref().and_then(|b| b.get("method")).cloned().unwrap_or(Value::Null),
                                        "tab_id": body.as_ref().and_then(|b| b.get("tab_id")).cloned().unwrap_or(Value::Null)
                                    }
                                }),
                            )
                        }
                    } else {
                        ("404 Not Found", json!({ "error": "not found" }))
                    };

                    let payload = serde_json::to_string(&resp_json).unwrap();
                    let raw_resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = sock.write_all(raw_resp.as_bytes()).await;
                });
            }
        });

        (format!("http://127.0.0.1:{port}"), seen)
    }

    #[tokio::test]
    async fn os_input_client_covers_control_input_and_bus_rpc() {
        let (base, seen) = start_mock_http().await;
        let client = OsInputClient::with_timeout(&base, "rust-tok", Duration::from_secs(5)).unwrap();

        let status = client.control_status("prof 1").await.unwrap();
        assert_eq!(status.profile_id, "prof 1");
        assert!(status.running);
        assert_eq!(status.pid, Some(5150));
        assert!(!status.cdp_enabled);
        assert!(status.bus_rpc_v2);
        assert_eq!(status.os_input_backend, "win32");
        let last_status = seen.lock().unwrap().last().unwrap().clone();
        assert_eq!(last_status.method, "GET");
        assert_eq!(last_status.auth.as_deref(), Some("Bearer rust-tok"));

        let mut mv = OsMoveRequest::new(100.0, 200.0);
        mv.target_width = Some(64.0);
        mv.viewport_offset_y = Some(80.0);
        mv.dpr = Some(1.5);
        client.move_to("prof 1", &mv).await.unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().method, "POST");
        assert_eq!(seen.lock().unwrap().last().unwrap().path, "/profiles/prof%201/input/move");
        assert_eq!(
            seen.lock().unwrap().last().unwrap().body.as_ref().unwrap(),
            &json!({ "x": 100.0, "y": 200.0, "target_width": 64.0, "viewport_offset_y": 80.0, "dpr": 1.5 })
        );

        let mut ck = OsClickRequest::new(120.0, 220.0);
        ck.button = Some("right".into());
        ck.click_count = Some(2);
        client.click("prof 1", &ck).await.unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().path, "/profiles/prof%201/input/click");
        assert_eq!(
            seen.lock().unwrap().last().unwrap().body.as_ref().unwrap(),
            &json!({ "x": 120.0, "y": 220.0, "button": "right", "click_count": 2 })
        );

        let mut dg = OsDragRequest::new(10.0, 20.0, 300.0, 400.0);
        dg.button = Some("left".into());
        client.drag("prof 1", &dg).await.unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().path, "/profiles/prof%201/input/drag");

        client.type_text("prof 1", "hello rust").await.unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().path, "/profiles/prof%201/input/type");
        assert_eq!(
            seen.lock().unwrap().last().unwrap().body.as_ref().unwrap(),
            &json!({ "text": "hello rust" })
        );

        client
            .key("prof 1", "Enter", Some(&["Control".into(), "Shift".into()]))
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().path, "/profiles/prof%201/input/key");
        assert_eq!(
            seen.lock().unwrap().last().unwrap().body.as_ref().unwrap(),
            &json!({ "key": "Enter", "modifiers": ["Control", "Shift"] })
        );

        let sc = OsScrollRequest::new(200.0, 300.0, 0.0, -120.0);
        client.scroll("prof 1", &sc).await.unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().path, "/profiles/prof%201/input/scroll");

        let rpc_res = client
            .bus_rpc("prof 1", "dom.bounds", Some(json!({ "selector": "#go" })), Some("tab-2"), Some(4000))
            .await
            .unwrap();
        assert_eq!(rpc_res, json!({ "echoed": "dom.bounds", "tab_id": "tab-2" }));

        let err = client.bus_rpc("prof 1", "fail.v1", None, None, None).await.unwrap_err();
        assert!(err.to_string().contains("BUS_RPC_UNSUPPORTED: v1 engine connected"), "{err}");

        // Validation
        assert!(client.move_to("prof 1", &OsMoveRequest::new(f64::NAN, 1.0)).await.is_err());
        assert!(client.type_text("prof 1", "").await.is_err());
        assert!(client.key("prof 1", "  ", None).await.is_err());
        assert!(client.bus_rpc("prof 1", "", None, None, None).await.is_err());
    }
}
