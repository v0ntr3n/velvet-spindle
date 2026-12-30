use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;
use url::Url;

use crate::auth::AuthProvider;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ControlStatus {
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

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: Option<String>,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code.as_deref() {
            Some(code) => write!(f, "HTTP {} [{code}]: {}", self.status.as_u16(), self.message),
            None => write!(f, "HTTP {}: {}", self.status.as_u16(), self.message),
        }
    }
}

impl std::error::Error for ApiError {}

fn encode_segment(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

fn validate_finite(name: &str, v: f64) -> Result<f64> {
    if !v.is_finite() {
        bail!("parameter '{name}' must be a finite number");
    }
    Ok(v)
}

fn validate_http_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("url must not be empty");
    }
    let parsed = Url::parse(trimmed).with_context(|| format!("invalid url: {trimmed}"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(trimmed.to_string()),
        other => bail!("refusing unsupported URL scheme '{other}' (expected http or https)"),
    }
}

fn extract_api_error(status: StatusCode, body_text: &str) -> ApiError {
    if let Ok(val) = serde_json::from_str::<Value>(body_text) {
        let code = val
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| {
                val.get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        let message = val
            .get("error")
            .and_then(Value::as_str)
            .or_else(|| {
                val.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
            })
            .or_else(|| val.get("message").and_then(Value::as_str))
            .unwrap_or(body_text)
            .to_string();
        ApiError {
            status,
            code,
            message,
        }
    } else {
        ApiError {
            status,
            code: None,
            message: body_text.trim().to_string(),
        }
    }
}

/// Discovers `ShardBrowser-Launcher.exe` (or Linux binary) for `launcher_ensure_running`.
pub fn discover_launcher_binary(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(p);
        if path.exists() {
            return Some(path);
        }
    }
    if let Some(raw) = std::env::var_os("SHARDX_LAUNCHER_BIN") {
        let path = PathBuf::from(raw);
        if path.exists() {
            return Some(path);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            #[cfg(windows)]
            let names = ["ShardBrowser-Launcher.exe", "ShardBrowser Launcher.exe"];
            #[cfg(not(windows))]
            let names = ["shardbrowser-launcher", "ShardBrowser-Launcher"];
            for name in names {
                let candidate = dir.join(name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        #[cfg(windows)]
        let fallbacks = [
            home.join("Downloads")
                .join("ShardBrowser-Full-win-x64")
                .join("ShardBrowser-Launcher.exe"),
        ];
        #[cfg(not(windows))]
        let fallbacks = [home
            .join("Downloads")
            .join("ShardBrowser-Full-linux-x64")
            .join("shardbrowser-launcher")];
        for candidate in fallbacks {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

#[derive(Clone)]
pub struct LauncherClient {
    http: reqwest::Client,
    auth: AuthProvider,
}

impl LauncherClient {
    pub fn new(auth: AuthProvider) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self { http, auth })
    }

    pub fn auth(&self) -> &AuthProvider {
        &self.auth
    }

    pub async fn health(&self) -> Result<Value> {
        let base = self.auth.api_base()?;
        let url = format!("{base}/health");
        let resp = self.http.get(&url).send().await.map_err(|err| {
            anyhow!(
                "ShardBrowser Launcher API not reachable at {base} ({err}) — run launcher_ensure_running or enable API in Settings -> API & MCP"
            )
        })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(extract_api_error(status, &text).into());
        }
        serde_json::from_str(&text)
            .with_context(|| format!("invalid JSON from /health: {text}"))
    }

    async fn request_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let base = self.auth.api_base()?;
        let url = format!("{base}{path}");

        for attempt in 0..2 {
            let token = self.auth.bearer_token()?;
            let mut req = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(&token);
            if let Some(payload) = body.as_ref() {
                req = req.json(payload);
            }
            let resp = req.send().await.map_err(|err| {
                anyhow!(
                    "ShardBrowser Launcher API not reachable at {base} ({err}) — run launcher_ensure_running or enable API in Settings -> API & MCP"
                )
            })?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                // Re-read settings.json / mint a fresh JWT once on 401.
                continue;
            }
            if !status.is_success() {
                return Err(extract_api_error(status, &text).into());
            }
            if text.trim().is_empty() {
                return Ok(json!({ "ok": true }));
            }
            return serde_json::from_str(&text)
                .with_context(|| format!("invalid JSON from {method} {path}: {text}"));
        }

        unreachable!("retry loop always returns on attempt 1")
    }

    pub async fn ensure_launcher_running(
        &self,
        launcher_bin: Option<&str>,
        wait_secs: u64,
    ) -> Result<Value> {
        if let Ok(h) = self.health().await {
            return Ok(json!({
                "ok": true,
                "already_running": true,
                "api_base": self.auth.api_base()?,
                "health": h,
            }));
        }

        let bin = discover_launcher_binary(launcher_bin).ok_or_else(|| {
            anyhow!(
                "ShardBrowser Launcher binary not found; pass launcher_bin or set SHARDX_LAUNCHER_BIN"
            )
        })?;
        let mut cmd = Command::new(&bin);
        if let Some(parent) = bin.parent() {
            cmd.current_dir(parent);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP so launcher outlives stdio checks cleanly.
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", bin.display()))?;
        let pid = child.id();
        drop(child);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs.clamp(1, 60));
        while tokio::time::Instant::now() < deadline {
            if let Ok(h) = self.health().await {
                return Ok(json!({
                    "ok": true,
                    "already_running": false,
                    "launched_path": bin.display().to_string(),
                    "pid": pid,
                    "api_base": self.auth.api_base()?,
                    "health": h,
                }));
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        bail!(
            "spawned {} (pid {:?}) but /health did not respond within {}s",
            bin.display(),
            pid,
            wait_secs.clamp(1, 60)
        )
    }

    pub async fn list_profiles(&self) -> Result<Value> {
        self.request_json(Method::GET, "/profiles", None).await
    }

    pub async fn get_profile(&self, id: &str) -> Result<Value> {
        self.request_json(
            Method::GET,
            &format!("/profiles/{}", encode_segment(id)),
            None,
        )
        .await
    }

    pub async fn new_fingerprint(&self, platform: Option<&str>, real_gpu: bool) -> Result<Value> {
        let mut path = match platform.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => format!("/fingerprint/new/{}", encode_segment(p)),
            None => "/fingerprint/new".to_string(),
        };
        if real_gpu {
            path.push_str("?real_gpu=true");
        }
        self.request_json(Method::GET, &path, None).await
    }

    pub async fn create_profile(&self, body: Value) -> Result<Value> {
        self.request_json(Method::POST, "/profiles", Some(body))
            .await
    }

    pub async fn delete_profile(&self, id: &str) -> Result<Value> {
        self.request_json(
            Method::DELETE,
            &format!("/profiles/{}", encode_segment(id)),
            None,
        )
        .await
    }

    pub async fn list_running(&self) -> Result<Value> {
        self.request_json(Method::GET, "/running", None).await
    }

    /// Always forces `zero_cdp: true`, `cdp: false`, and `control_mode: "os_input"`.
    pub async fn start_profile_zero_cdp(
        &self,
        id: &str,
        headless: Option<bool>,
        lean: Option<bool>,
        password: Option<&str>,
    ) -> Result<Value> {
        let mut body = json!({
            "zero_cdp": true,
            "cdp": false,
            "control_mode": "os_input",
        });
        if let Some(h) = headless {
            body["headless"] = json!(h);
        }
        if let Some(l) = lean {
            body["lean"] = json!(l);
        }
        if let Some(pw) = password.filter(|s| !s.is_empty()) {
            body["password"] = json!(pw);
        }
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/start", encode_segment(id)),
            Some(body),
        )
        .await
    }

    pub async fn stop_profile(&self, id: &str) -> Result<Value> {
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/stop", encode_segment(id)),
            None,
        )
        .await
    }

    pub async fn control_status(&self, id: &str) -> Result<ControlStatus> {
        let val = self
            .request_json(
                Method::GET,
                &format!("/profiles/{}/control", encode_segment(id)),
                None,
            )
            .await?;
        serde_json::from_value(val).context("invalid ControlStatus JSON from /control")
    }

    pub async fn os_move(&self, id: &str, mut body: Value) -> Result<Value> {
        let x = body.get("x").and_then(Value::as_f64).ok_or_else(|| anyhow!("missing numeric 'x'"))?;
        let y = body.get("y").and_then(Value::as_f64).ok_or_else(|| anyhow!("missing numeric 'y'"))?;
        body["x"] = json!(validate_finite("x", x)?);
        body["y"] = json!(validate_finite("y", y)?);
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/input/move", encode_segment(id)),
            Some(body),
        )
        .await
    }

    pub async fn os_click(&self, id: &str, mut body: Value) -> Result<Value> {
        let x = body.get("x").and_then(Value::as_f64).ok_or_else(|| anyhow!("missing numeric 'x'"))?;
        let y = body.get("y").and_then(Value::as_f64).ok_or_else(|| anyhow!("missing numeric 'y'"))?;
        body["x"] = json!(validate_finite("x", x)?);
        body["y"] = json!(validate_finite("y", y)?);
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/input/click", encode_segment(id)),
            Some(body),
        )
        .await
    }

    pub async fn os_drag(&self, id: &str, mut body: Value) -> Result<Value> {
        for field in ["from_x", "from_y", "to_x", "to_y"] {
            let v = body
                .get(field)
                .and_then(Value::as_f64)
                .ok_or_else(|| anyhow!("missing numeric '{field}'"))?;
            body[field] = json!(validate_finite(field, v)?);
        }
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/input/drag", encode_segment(id)),
            Some(body),
        )
        .await
    }

    pub async fn os_type(&self, id: &str, text: &str) -> Result<Value> {
        if text.is_empty() {
            bail!("'text' must not be empty");
        }
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/input/type", encode_segment(id)),
            Some(json!({ "text": text })),
        )
        .await
    }

    pub async fn os_key(&self, id: &str, key: &str, modifiers: Option<Vec<String>>) -> Result<Value> {
        if key.trim().is_empty() {
            bail!("'key' must not be empty");
        }
        let mut body = json!({ "key": key });
        if let Some(mods) = modifiers {
            if !mods.is_empty() {
                body["modifiers"] = json!(mods);
            }
        }
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/input/key", encode_segment(id)),
            Some(body),
        )
        .await
    }

    pub async fn os_scroll(&self, id: &str, mut body: Value) -> Result<Value> {
        for field in ["x", "y", "dx", "dy"] {
            let v = body
                .get(field)
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            body[field] = json!(validate_finite(field, v)?);
        }
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/input/scroll", encode_segment(id)),
            Some(body),
        )
        .await
    }

    pub async fn bus_rpc(
        &self,
        id: &str,
        method: &str,
        params: Option<Value>,
        tab_id: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Value> {
        let trimmed = method.trim();
        if trimmed.is_empty() {
            bail!("'method' must not be empty");
        }
        let mut body = json!({
            "method": trimmed,
            "params": params.unwrap_or_else(|| json!({})),
        });
        if let Some(t) = tab_id.filter(|s| !s.is_empty()) {
            body["tab_id"] = json!(t);
        }
        if let Some(ms) = timeout_ms {
            body["timeout_ms"] = json!(ms.clamp(100, 60_000));
        }
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/bus/rpc", encode_segment(id)),
            Some(body),
        )
        .await
    }

    /// Navigates using Control Bus v2 `nav.goto` when available; falls back cleanly to
    /// Zero-CDP OS keyboard (`Ctrl+L` -> `os_type(url)` -> `Enter`) when v2 RPC is unavailable.
    pub async fn os_navigate(
        &self,
        id: &str,
        url: &str,
        tab_id: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Value> {
        let clean_url = validate_http_url(url)?;
        let status = self.control_status(id).await?;
        if !status.running {
            bail!("profile '{id}' is not running; call start_profile_zero_cdp first");
        }

        if status.bus_rpc_v2 {
            match self
                .bus_rpc(
                    id,
                    "nav.goto",
                    Some(json!({ "url": clean_url })),
                    tab_id,
                    timeout_ms,
                )
                .await
            {
                Ok(res) => {
                    return Ok(json!({
                        "ok": true,
                        "via": "bus_rpc",
                        "url": clean_url,
                        "result": res,
                    }));
                }
                Err(err) => {
                    let is_unsupported = err
                        .downcast_ref::<ApiError>()
                        .is_some_and(|e| {
                            e.status == StatusCode::CONFLICT
                                || e.code.as_deref() == Some("BUS_RPC_UNSUPPORTED")
                        });
                    if !is_unsupported {
                        return Err(err);
                    }
                }
            }
        }

        self.os_key(id, "l", Some(vec!["Control".to_string()])).await?;
        tokio::time::sleep(Duration::from_millis(90)).await;
        self.os_type(id, &clean_url).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;
        self.os_key(id, "Enter", None).await?;
        Ok(json!({
            "ok": true,
            "via": "os_keyboard_address_bar",
            "url": clean_url,
        }))
    }

    pub async fn list_proxies(&self) -> Result<Value> {
        self.request_json(Method::GET, "/proxies", None).await
    }

    pub async fn add_proxy(&self, body: Value) -> Result<Value> {
        self.request_json(Method::POST, "/proxies", Some(body))
            .await
    }

    pub async fn export_cookies(&self, id: &str) -> Result<Value> {
        self.request_json(
            Method::GET,
            &format!("/profiles/{}/cookies", encode_segment(id)),
            None,
        )
        .await
    }

    pub async fn import_cookies(&self, id: &str, cookies: Value) -> Result<Value> {
        self.request_json(
            Method::POST,
            &format!("/profiles/{}/cookies", encode_segment(id)),
            Some(json!({ "cookies": cookies })),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone, Default)]
    struct RecordedReq {
        method: String,
        path: String,
        auth: Option<String>,
        body: String,
    }

    async fn spawn_mock_server<F>(handler: F) -> (String, Arc<Mutex<Vec<RecordedReq>>>)
    where
        F: Fn(&RecordedReq) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = recorded.clone();
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rec = rec_clone.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(4096);
                    let mut chunk = [0u8; 2048];
                    let header_end;
                    loop {
                        let n = match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = header_str.lines();
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let mut auth = None;
                    let mut content_len = 0usize;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("authorization") {
                                auth = Some(v.trim().to_string());
                            } else if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    while buf.len() < header_end + content_len {
                        let n = match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..(header_end + content_len).min(buf.len())],
                    )
                    .to_string();
                    let req = RecordedReq {
                        method,
                        path,
                        auth,
                        body,
                    };
                    let (code, resp_body) = handler(&req);
                    rec.lock().unwrap().push(req);
                    let resp = format!(
                        "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        (format!("http://{addr}"), recorded)
    }

    #[tokio::test]
    async fn start_profile_zero_cdp_enforces_zero_cdp_and_bearer_auth() {
        let (base, recorded) = spawn_mock_server(|req| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/profiles/p1/start") => {
                (200, r#"{"running":true,"cdp":null,"zero_cdp":true}"#.to_string())
            }
            _ => (404, r#"{"error":"not found"}"#.to_string()),
        })
        .await;

        let auth = AuthProvider::with_explicit(base, Some("tok123".into()), None, false).unwrap();
        let client = LauncherClient::new(auth).unwrap();
        let res = client
            .start_profile_zero_cdp("p1", Some(false), None, None)
            .await
            .unwrap();
        assert_eq!(res["zero_cdp"], true);

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].auth.as_deref(), Some("Bearer tok123"));
        let sent: Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(sent["zero_cdp"], true);
        assert_eq!(sent["cdp"], false);
        assert_eq!(sent["control_mode"], "os_input");
    }

    #[tokio::test]
    async fn os_navigate_falls_back_from_409_bus_rpc_unsupported_to_keyboard() {
        let (base, recorded) = spawn_mock_server(|req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/profiles/p1/control") => (
                200,
                r#"{"profile_id":"p1","running":true,"pid":4242,"cdp_enabled":false,"cdp_ws_url":null,"bus_connected":true,"bus_rpc_v2":true,"os_input_available":true,"os_input_backend":"win32","recommended_mode":"os_input"}"#.to_string(),
            ),
            ("POST", "/profiles/p1/bus/rpc") => (
                409,
                r#"{"ok":false,"error":{"code":"BUS_RPC_UNSUPPORTED","message":"v1 engine"}}"#.to_string(),
            ),
            ("POST", "/profiles/p1/input/key") | ("POST", "/profiles/p1/input/type") => {
                (200, r#"{"ok":true}"#.to_string())
            }
            _ => (404, r#"{"error":"not found"}"#.to_string()),
        })
        .await;

        let auth = AuthProvider::with_explicit(base, Some("tok".into()), None, false).unwrap();
        let client = LauncherClient::new(auth).unwrap();
        let res = client
            .os_navigate("p1", "https://127.0.0.1:8080/test", None, None)
            .await
            .unwrap();
        assert_eq!(res["via"], "os_keyboard_address_bar");

        let reqs = recorded.lock().unwrap();
        let paths: Vec<&str> = reqs.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/profiles/p1/control",
                "/profiles/p1/bus/rpc",
                "/profiles/p1/input/key",
                "/profiles/p1/input/type",
                "/profiles/p1/input/key",
            ]
        );
        let first_key: Value = serde_json::from_str(&reqs[2].body).unwrap();
        assert_eq!(first_key["key"], "l");
        assert_eq!(first_key["modifiers"], json!(["Control"]));
        let typed: Value = serde_json::from_str(&reqs[3].body).unwrap();
        assert_eq!(typed["text"], "https://127.0.0.1:8080/test");
        let enter_key: Value = serde_json::from_str(&reqs[4].body).unwrap();
        assert_eq!(enter_key["key"], "Enter");
    }

    #[tokio::test]
    async fn os_navigate_uses_bus_rpc_when_supported() {
        let (base, recorded) = spawn_mock_server(|req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/profiles/p1/control") => (
                200,
                r#"{"profile_id":"p1","running":true,"pid":4242,"cdp_enabled":false,"cdp_ws_url":null,"bus_connected":true,"bus_rpc_v2":true,"os_input_available":true,"os_input_backend":"win32","recommended_mode":"os_input"}"#.to_string(),
            ),
            ("POST", "/profiles/p1/bus/rpc") => (
                200,
                r#"{"ok":true,"result":{"url":"http://127.0.0.1/ok"}}"#.to_string(),
            ),
            _ => (404, r#"{"error":"not found"}"#.to_string()),
        })
        .await;

        let auth = AuthProvider::with_explicit(base, Some("tok".into()), None, false).unwrap();
        let client = LauncherClient::new(auth).unwrap();
        let res = client
            .os_navigate("p1", "http://127.0.0.1/ok", None, Some(5000))
            .await
            .unwrap();
        assert_eq!(res["via"], "bus_rpc");
        assert_eq!(recorded.lock().unwrap().len(), 2);
    }
}
