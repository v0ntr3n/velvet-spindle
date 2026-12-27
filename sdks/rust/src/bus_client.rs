//! NDJSON-over-TCP Control Bus v2 client matching `docs/control-bus-v2.md`.
//!
//! Features:
//! - Loopback TCP (`127.0.0.1:<port>`) with `TCP_NODELAY` enabled immediately
//! - Control Bus v2 `Hello` handshake (`protocol_version: 2`, `capabilities: ["rpc-v2"]`)
//! - Concurrent correlated RPCs (`{ id, tab_id?, method, params }` ↔ `{ id, ok, result?, error? }`)
//! - Per-RPC timeout cleanup (no leaked waiters) and immediate EOF / disconnect drain
//! - Always compiled (both default features and `--no-default-features`)

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub const BUS_PROTOCOL_VERSION: u32 = 2;
pub const BUS_CAPABILITY_RPC_V2: &str = "rpc-v2";
const OUTBOUND_CAPACITY: usize = 512;

/// Window geometry advertised in `Hello.win`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusWindowBox {
    #[serde(default)]
    pub w: i32,
    #[serde(default)]
    pub h: i32,
    #[serde(default)]
    pub max_w: i32,
    #[serde(default)]
    pub max_h: i32,
    #[serde(default)]
    pub fixed: bool,
}

/// Control Bus `Hello` greeting payload (`docs/control-bus-v2.md` §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusHello {
    pub hello: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub win: BusWindowBox,
    #[serde(default)]
    pub quit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Connection & handshake options for [`BusClient::connect`].
#[derive(Debug, Clone)]
pub struct BusClientOptions {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub group: String,
    pub profile: String,
    pub win: BusWindowBox,
    pub quit: bool,
    pub protocol_version: Option<u32>,
    pub capabilities: Vec<String>,
    pub timeout: Duration,
    pub send_hello: bool,
}

impl Default for BusClientOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 0,
            token: String::new(),
            group: "default".to_string(),
            profile: String::new(),
            win: BusWindowBox::default(),
            quit: true,
            protocol_version: Some(BUS_PROTOCOL_VERSION),
            capabilities: vec![BUS_CAPABILITY_RPC_V2.to_string()],
            timeout: Duration::from_secs(10),
            send_hello: true,
        }
    }
}

/// Structured Control Bus v2 RPC error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusRpcError {
    pub code: String,
    pub message: String,
}

impl BusRpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn disconnected(message: impl Into<String>) -> Self {
        Self::new("DISCONNECTED", message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new("TIMEOUT", message)
    }
}

impl fmt::Display for BusRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            f.write_str(&self.code)
        } else {
            write!(f, "{}: {}", self.code, self.message)
        }
    }
}

impl std::error::Error for BusRpcError {}

/// Normalize a JSON RPC correlation ID (non-empty string or integer) to its canonical string key.
pub fn normalize_rpc_id(id: &Value) -> Option<String> {
    match id {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Some(u.to_string())
            } else {
                n.as_i64().map(|i| i.to_string())
            }
        }
        _ => None,
    }
}

/// Whether `val` is a Control Bus v2 RPC packet (must never fan out as a v1 action).
pub fn is_v2_rpc_packet(val: &Value) -> bool {
    let Some(m) = val.as_object() else {
        return false;
    };
    if m.get("v").and_then(|v| v.as_u64()) == Some(2) {
        return true;
    }
    m.contains_key("id")
        && (m.contains_key("method")
            || m.contains_key("ok")
            || m.contains_key("result")
            || m.contains_key("error"))
}

/// Whether `val` is a legacy v1 mirrored action packet (`"t"` present and not a v2 RPC).
pub fn is_bus_action_packet(val: &Value) -> bool {
    let Some(m) = val.as_object() else {
        return false;
    };
    if is_v2_rpc_packet(val) {
        return false;
    }
    m.contains_key("t")
}

/// Capability negotiation rule from `docs/control-bus-v2.md` §3.
pub fn hello_supports_rpc(hello: &BusHello) -> bool {
    hello.protocol_version.is_some_and(|v| v >= 2)
        || hello.capabilities.iter().any(|c| c == BUS_CAPABILITY_RPC_V2)
}

#[derive(Default)]
struct ClientState {
    closed: bool,
    next_rpc_id: u64,
    peer_hello: Option<BusHello>,
    pending: HashMap<String, oneshot::Sender<std::result::Result<Value, BusRpcError>>>,
}

fn lock_state(state: &Mutex<ClientState>) -> MutexGuard<'_, ClientState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn fail_all_pending(state: &Mutex<ClientState>, reason: &str) {
    let drained: Vec<_> = {
        let mut st = lock_state(state);
        st.closed = true;
        st.pending.drain().collect()
    };
    for (_id, tx) in drained {
        let _ = tx.send(Err(BusRpcError::disconnected(reason)));
    }
}

fn parse_rpc_reply(
    m: &serde_json::Map<String, Value>,
) -> Option<(String, std::result::Result<Value, BusRpcError>)> {
    if m.contains_key("method") {
        return None;
    }
    if !(m.contains_key("ok") || m.contains_key("result") || m.contains_key("error")) {
        return None;
    }
    let id = m.get("id").and_then(normalize_rpc_id)?;
    let parsed_err = m.get("error").and_then(|e| {
        if e.is_null() {
            return None;
        }
        if let Some(obj) = e.as_object() {
            let code = match obj.get("code") {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                Some(other) if !other.is_null() => other.to_string(),
                _ => "RPC_ERROR".to_string(),
            };
            let message = obj
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| e.to_string());
            Some(BusRpcError::new(code, message))
        } else {
            Some(BusRpcError::new("RPC_ERROR", e.to_string()))
        }
    });
    let ok = m
        .get("ok")
        .and_then(|v| v.as_bool())
        .unwrap_or(parsed_err.is_none());
    if !ok || parsed_err.is_some() {
        let err = parsed_err.unwrap_or_else(|| BusRpcError::new("RPC_ERROR", "RPC failed"));
        return Some((id, Err(err)));
    }
    let result = m.get("result").cloned().unwrap_or(Value::Null);
    Some((id, Ok(result)))
}

/// Async NDJSON-over-TCP Control Bus v2 client supporting concurrent correlated RPCs.
pub struct BusClient {
    default_timeout: Duration,
    tx: Mutex<Option<mpsc::Sender<String>>>,
    state: Arc<Mutex<ClientState>>,
    reader: Mutex<Option<JoinHandle<()>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl BusClient {
    /// Connect to a Control Bus v2 TCP endpoint, enable `TCP_NODELAY`, and send `Hello`.
    pub async fn connect(opts: BusClientOptions) -> std::result::Result<Self, BusRpcError> {
        if opts.port == 0 {
            return Err(BusRpcError::new("INVALID_PARAMS", "port must be 1..=65535"));
        }
        let addr = format!("{}:{}", opts.host, opts.port);
        let stream = tokio::time::timeout(opts.timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| BusRpcError::timeout(format!("connect {addr} timed out")))?
            .map_err(|e| BusRpcError::disconnected(format!("connect {addr} failed: {e}")))?;
        let _ = stream.set_nodelay(true);

        let (read_half, mut write_half) = stream.into_split();
        let (tx, mut rx) = mpsc::channel::<String>(OUTBOUND_CAPACITY);
        let state = Arc::new(Mutex::new(ClientState::default()));

        let state_writer = state.clone();
        let writer = tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if let Err(e) = write_half.write_all(line.as_bytes()).await {
                    fail_all_pending(&state_writer, &format!("control bus write error: {e}"));
                    return;
                }
            }
            let _ = write_half.shutdown().await;
        });

        let state_reader = state.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(read_half).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        let Some(obj) = val.as_object() else {
                            continue;
                        };
                        if obj.get("hello").and_then(|v| v.as_str()).is_some() {
                            if let Ok(h) = serde_json::from_value::<BusHello>(val.clone()) {
                                lock_state(&state_reader).peer_hello = Some(h);
                            }
                            continue;
                        }
                        if let Some((id, reply)) = parse_rpc_reply(obj) {
                            let waiter = lock_state(&state_reader).pending.remove(&id);
                            if let Some(waiter) = waiter {
                                let _ = waiter.send(reply);
                            }
                        }
                    }
                    Ok(None) => {
                        fail_all_pending(&state_reader, "control bus socket reached EOF");
                        return;
                    }
                    Err(e) => {
                        fail_all_pending(&state_reader, &format!("control bus read error: {e}"));
                        return;
                    }
                }
            }
        });

        let client = Self {
            default_timeout: opts.timeout,
            tx: Mutex::new(Some(tx)),
            state,
            reader: Mutex::new(Some(reader)),
            writer: Mutex::new(Some(writer)),
        };

        if opts.send_hello {
            let hello = BusHello {
                hello: opts.group,
                token: opts.token,
                profile: opts.profile,
                win: opts.win,
                quit: opts.quit,
                protocol_version: opts.protocol_version,
                capabilities: opts.capabilities,
            };
            let line = serde_json::to_value(&hello)
                .map_err(|e| BusRpcError::new("INVALID_PARAMS", e.to_string()))?;
            if let Err(err) = client.send_line(&line).await {
                client.close().await;
                return Err(err);
            }
        }

        Ok(client)
    }

    /// Whether the underlying TCP connection has closed.
    pub fn is_closed(&self) -> bool {
        lock_state(&self.state).closed
    }

    /// Number of currently in-flight correlated RPC requests.
    pub fn pending_count(&self) -> usize {
        lock_state(&self.state).pending.len()
    }

    /// Peer `Hello` greeting if one was received on this socket.
    pub fn peer_hello(&self) -> Option<BusHello> {
        lock_state(&self.state).peer_hello.clone()
    }

    /// Send a raw NDJSON JSON line onto the bus socket.
    pub async fn send_line(&self, payload: &Value) -> std::result::Result<(), BusRpcError> {
        let sender = {
            if lock_state(&self.state).closed {
                return Err(BusRpcError::disconnected("control bus client is closed"));
            }
            self.tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| BusRpcError::disconnected("control bus client is closed"))?
        };
        let mut line = serde_json::to_string(payload)
            .map_err(|e| BusRpcError::new("INVALID_PARAMS", e.to_string()))?;
        line.push('\n');
        sender
            .send(line)
            .await
            .map_err(|_| BusRpcError::disconnected("control bus writer closed"))
    }

    /// Issue a correlated Control Bus v2 RPC call and await its `result`.
    pub async fn rpc(
        &self,
        method: &str,
        params: Value,
        tab_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Value, BusRpcError> {
        let method = method.trim();
        if method.is_empty() {
            return Err(BusRpcError::new("INVALID_PARAMS", "method must be a non-empty string"));
        }
        let eff_timeout = timeout.unwrap_or(self.default_timeout);
        let (tx_reply, rx_reply) = oneshot::channel();
        let req_id = {
            let mut st = lock_state(&self.state);
            if st.closed {
                return Err(BusRpcError::disconnected("control bus client is closed"));
            }
            st.next_rpc_id += 1;
            let id = st.next_rpc_id.to_string();
            st.pending.insert(id.clone(), tx_reply);
            id
        };

        let mut frame = serde_json::Map::new();
        frame.insert("id".into(), Value::String(req_id.clone()));
        if let Some(tid) = tab_id.filter(|s| !s.is_empty()) {
            frame.insert("tab_id".into(), Value::String(tid.to_string()));
        }
        frame.insert("method".into(), Value::String(method.to_string()));
        frame.insert("params".into(), params);

        if let Err(err) = self.send_line(&Value::Object(frame)).await {
            lock_state(&self.state).pending.remove(&req_id);
            return Err(err);
        }

        match tokio::time::timeout(eff_timeout, rx_reply).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(BusRpcError::disconnected("control bus disconnected before reply")),
            Err(_) => {
                lock_state(&self.state).pending.remove(&req_id);
                Err(BusRpcError::timeout(format!(
                    "bus rpc '{method}' timed out after {}ms",
                    eff_timeout.as_millis()
                )))
            }
        }
    }

    /// Convenience helper for `nav.goto`.
    pub async fn nav_goto(
        &self,
        url: &str,
        wait_until: Option<&str>,
        tab_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Value, BusRpcError> {
        let mut params = serde_json::Map::new();
        params.insert("url".into(), Value::String(url.to_string()));
        if let Some(wu) = wait_until {
            params.insert("wait_until".into(), Value::String(wu.to_string()));
        }
        if let Some(t) = timeout {
            params.insert("timeout_ms".into(), json!(t.as_millis() as u64));
        }
        self.rpc("nav.goto", Value::Object(params), tab_id, timeout).await
    }

    /// Convenience helper for `dom.query`.
    pub async fn dom_query(
        &self,
        selector: &str,
        all: Option<bool>,
        pierce_shadow: Option<bool>,
        tab_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Value, BusRpcError> {
        let mut params = serde_json::Map::new();
        params.insert("selector".into(), Value::String(selector.to_string()));
        if let Some(a) = all {
            params.insert("all".into(), Value::Bool(a));
        }
        if let Some(ps) = pierce_shadow {
            params.insert("pierce_shadow".into(), Value::Bool(ps));
        }
        self.rpc("dom.query", Value::Object(params), tab_id, timeout).await
    }

    /// Convenience helper for `dom.bounds`.
    pub async fn dom_bounds(
        &self,
        selector: &str,
        tab_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Value, BusRpcError> {
        self.rpc("dom.bounds", json!({ "selector": selector }), tab_id, timeout)
            .await
    }

    /// Convenience helper for `page.info`.
    pub async fn page_info(
        &self,
        tab_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Value, BusRpcError> {
        self.rpc("page.info", json!({}), tab_id, timeout).await
    }

    /// Convenience helper for `page.metrics`.
    pub async fn page_metrics(
        &self,
        tab_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Value, BusRpcError> {
        self.rpc("page.metrics", json!({}), tab_id, timeout).await
    }

    /// Convenience helper for `tab.list`.
    pub async fn tab_list(&self, timeout: Option<Duration>) -> std::result::Result<Value, BusRpcError> {
        self.rpc("tab.list", json!({}), None, timeout).await
    }

    /// Close the connection cleanly and fail any in-flight RPCs with `DISCONNECTED`.
    pub async fn close(&self) {
        fail_all_pending(&self.state, "control bus client closed");
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            handle.abort();
        }
        if let Some(handle) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), handle).await;
        }
    }
}

impl Drop for BusClient {
    fn drop(&mut self) {
        fail_all_pending(&self.state, "control bus client dropped");
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            handle.abort();
        }
        if let Some(handle) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn protocol_predicates_and_id_normalization() {
        assert_eq!(normalize_rpc_id(&json!("42")), Some("42".into()));
        assert_eq!(normalize_rpc_id(&json!(42)), Some("42".into()));
        assert_eq!(normalize_rpc_id(&json!("")), None);
        assert_eq!(normalize_rpc_id(&json!(null)), None);

        assert!(is_v2_rpc_packet(&json!({ "id": "1", "method": "page.info" })));
        assert!(is_v2_rpc_packet(&json!({ "v": 2, "t": "mouse" })));
        assert!(!is_v2_rpc_packet(&json!({ "t": "mouse", "x": 1, "y": 2 })));
        assert!(is_bus_action_packet(&json!({ "t": "mouse", "x": 1, "y": 2 })));
        assert!(!is_bus_action_packet(&json!({ "id": "1", "ok": true, "t": "spoof" })));

        let v2_hello = BusHello {
            hello: "default".into(),
            token: String::new(),
            profile: String::new(),
            win: BusWindowBox::default(),
            quit: true,
            protocol_version: Some(2),
            capabilities: vec![],
        };
        assert!(hello_supports_rpc(&v2_hello));

        let cap_hello = BusHello {
            protocol_version: None,
            capabilities: vec!["rpc-v2".into()],
            ..v2_hello.clone()
        };
        assert!(hello_supports_rpc(&cap_hello));

        let v1_hello = BusHello {
            protocol_version: Some(1),
            capabilities: vec![],
            ..v2_hello
        };
        assert!(!hello_supports_rpc(&v1_hello));
    }

    #[tokio::test]
    async fn bus_client_hello_concurrent_rpcs_errors_timeout_and_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_hello: Arc<Mutex<Option<BusHello>>> = Arc::new(Mutex::new(None));
        let seen_hello_bg = seen_hello.clone();

        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else { return };
            let (read_half, write_half) = stream.into_split();
            let write_arc = Arc::new(tokio::sync::Mutex::new(write_half));
            let mut lines = BufReader::new(read_half).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };
                if val.get("hello").is_some() {
                    *seen_hello_bg.lock().unwrap() = serde_json::from_value(val).ok();
                    let greeting = concat!(
                        "{\"hello\":\"broker\",\"protocol_version\":2,\"capabilities\":[\"rpc-v2\"]}\n",
                        "{\"t\":\"mouse\",\"x\":10,\"y\":20}\n",
                        "{malformed-json\n"
                    );
                    let mut w = write_arc.lock().await;
                    let _ = w.write_all(greeting.as_bytes()).await;
                    continue;
                }
                let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let id_str = val.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let tab_id = val.get("tab_id").and_then(|v| v.as_str()).map(|s| s.to_string());
                match method {
                    "slow.one" => {
                        let w_clone = write_arc.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let num_id: u64 = id_str.parse().unwrap_or(0);
                            let line = format!(
                                "{}\n",
                                json!({ "v": 2, "id": num_id, "ok": true, "result": { "seq": "slow" } })
                            );
                            let mut w = w_clone.lock().await;
                            let _ = w.write_all(line.as_bytes()).await;
                        });
                    }
                    "fast.two" => {
                        let line = format!(
                            "{}\n",
                            json!({ "id": id_str, "ok": true, "result": { "seq": "fast", "tab": tab_id } })
                        );
                        let mut w = write_arc.lock().await;
                        let _ = w.write_all(line.as_bytes()).await;
                    }
                    "page.info" => {
                        let line = format!(
                            "{}\n",
                            json!({ "id": id_str, "ok": true, "result": { "url": "http://127.0.0.1/", "title": "Rs" } })
                        );
                        let mut w = write_arc.lock().await;
                        let _ = w.write_all(line.as_bytes()).await;
                    }
                    "err.tab" => {
                        let line = format!(
                            "{}\n",
                            json!({ "id": id_str, "ok": false, "error": { "code": "NO_SUCH_TAB", "message": "gone" } })
                        );
                        let mut w = write_arc.lock().await;
                        let _ = w.write_all(line.as_bytes()).await;
                    }
                    "err.num" => {
                        let line = format!(
                            "{}\n",
                            json!({ "id": id_str, "ok": false, "error": { "code": 502, "message": "upstream" } })
                        );
                        let mut w = write_arc.lock().await;
                        let _ = w.write_all(line.as_bytes()).await;
                    }
                    "never.reply" => {}
                    "drop.eof" => {
                        break;
                    }
                    _ => {}
                }
            }
        });

        let bus = BusClient::connect(BusClientOptions {
            port,
            token: "rs-bus-tok".into(),
            group: "sync-rs".into(),
            profile: "p-rs".into(),
            timeout: Duration::from_secs(2),
            ..Default::default()
        })
        .await
        .unwrap();

        let (r1, r2, r3) = tokio::join!(
            bus.rpc("slow.one", json!({ "a": 1 }), None, None),
            bus.rpc("fast.two", json!({ "b": 2 }), Some("tab-4"), None),
            bus.page_info(None, None),
        );
        assert_eq!(r1.unwrap(), json!({ "seq": "slow" }));
        assert_eq!(r2.unwrap(), json!({ "seq": "fast", "tab": "tab-4" }));
        assert_eq!(r3.unwrap(), json!({ "url": "http://127.0.0.1/", "title": "Rs" }));
        assert_eq!(bus.pending_count(), 0);

        let hello = seen_hello.lock().unwrap().clone().expect("server received hello");
        assert_eq!(hello.hello, "sync-rs");
        assert_eq!(hello.token, "rs-bus-tok");
        assert_eq!(hello.profile, "p-rs");
        assert_eq!(hello.protocol_version, Some(2));
        assert_eq!(hello.capabilities, vec!["rpc-v2".to_string()]);
        assert!(hello_supports_rpc(&bus.peer_hello().unwrap()));

        let err_tab = bus.rpc("err.tab", json!({}), None, None).await.unwrap_err();
        assert_eq!(err_tab.code, "NO_SUCH_TAB");
        let err_num = bus.rpc("err.num", json!({}), None, None).await.unwrap_err();
        assert_eq!(err_num.code, "502");

        // Per-call timeout removes pending entry (zero leak)
        let err_to = bus
            .rpc("never.reply", json!({}), None, Some(Duration::from_millis(80)))
            .await
            .unwrap_err();
        assert_eq!(err_to.code, "TIMEOUT");
        assert_eq!(bus.pending_count(), 0);

        // Sudden EOF fails all in-flight RPCs with DISCONNECTED
        let (hang_res, drop_res) = tokio::join!(
            bus.rpc("never.reply", json!({}), None, Some(Duration::from_secs(5))),
            async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                bus.rpc("drop.eof", json!({}), None, Some(Duration::from_secs(5))).await
            }
        );
        assert_eq!(hang_res.unwrap_err().code, "DISCONNECTED");
        assert_eq!(drop_res.unwrap_err().code, "DISCONNECTED");
        assert!(bus.is_closed());
        assert_eq!(bus.pending_count(), 0);

        assert_eq!(
            bus.page_info(None, None).await.unwrap_err().code,
            "DISCONNECTED"
        );
        bus.close().await;
    }
}
