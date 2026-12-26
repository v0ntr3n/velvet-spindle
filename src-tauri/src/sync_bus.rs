//! Loopback broker for window sync: one TCP connection per browser, one JSON
//! line per input event, copied to the group's other members. Read only for
//! its "t", which marks an action: nothing else a member sends is passed on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

/// Told to the windows when what `helper_profiles` answers may have changed (no polling for it).
pub const HELPER_CHANGED: &str = "helper-changed";

fn helper_moved() {
    crate::notify_event(HELPER_CHANGED, serde_json::Value::Null);
}

/// Bounded per-member outbound queue capacity: prevents a wedged browser from
/// causing unbounded memory growth in the launcher.
const MEMBER_OUTBOUND_CAPACITY: usize = 512;

fn try_send_member(tx: &mpsc::Sender<String>, profile: &str, id: u64, msg: String) -> bool {
    match tx.try_send(msg) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            eprintln!(
                "[bus] outbound queue full ({MEMBER_OUTBOUND_CAPACITY}) for member {id} ('{profile}'); dropping frame"
            );
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

/// One connected browser.
struct Member {
    id: u64,
    /// The profile this window runs; the panel names and addresses members by it.
    profile: String,
    /// Held out without leaving: neither sends nor receives while excluded.
    excluded: bool,
    /// The box this window may occupy: the layout's only input besides the screen.
    win: WindowBox,
    /// Its greeting said it knows `{"quit":true}`; an older engine would ignore the line.
    quits: bool,
    /// Protocol version advertised in `Hello` (None for v1 engines).
    #[allow(dead_code)]
    protocol_version: Option<u32>,
    /// Capability flags advertised in `Hello` (e.g. `"rpc-v2"`).
    #[allow(dead_code)]
    capabilities: Vec<String>,
    tx: mpsc::Sender<String>,
}

impl Member {
    fn try_send(&self, msg: String) -> bool {
        try_send_member(&self.tx, &self.profile, self.id, msg)
    }

    #[allow(dead_code)]
    fn supports_rpc(&self) -> bool {
        self.protocol_version.is_some_and(|v| v >= 2)
            || self.capabilities.iter().any(|c| c == "rpc-v2")
    }
}

/// Structured error returned by a browser on a failed v2 RPC call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

/// Parsed v2 RPC reply from a browser member.
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct RpcReply {
    ok: bool,
    result: serde_json::Value,
    error: Option<RpcError>,
}

#[derive(Serialize)]
#[allow(dead_code)]
struct RpcRequest<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tab_id: Option<&'a str>,
    method: &'a str,
    params: &'a serde_json::Value,
}

#[derive(Default)]
struct State {
    /// group name -> members
    groups: HashMap<String, Vec<Member>>,
    /// group name -> suspended
    paused: HashMap<String, bool>,
    /// group name -> id of the member that published most recently
    driving: HashMap<String, u64>,
    /// group name -> layout last asked for and the area it used. Remembered so a
    /// window that comes up after the layout was chosen is placed too.
    arranged: HashMap<String, (Layout, (i32, i32, i32, i32))>,
    /// profile -> what the page helper last found there.
    helper: HashMap<String, serde_json::Value>,
    /// profile -> the field set the panel was dismissed for. Closing the panel
    /// answers about THIS page; a different field set is a different question.
    helper_dismissed: HashMap<String, String>,
    /// (member_id, normalized_rpc_id) -> reply channel for in-flight v2 RPCs.
    pending_rpc: HashMap<(u64, String), oneshot::Sender<RpcReply>>,
    next_id: u64,
    #[allow(dead_code)]
    next_rpc_id: u64,
}

pub struct Bus {
    pub port: u16,
    pub token: String,
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberStatus {
    pub profile: String,
    pub excluded: bool,
    /// True for the window that published most recently — the one driving.
    pub driving: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupStatus {
    pub group: String,
    pub members: Vec<MemberStatus>,
    pub paused: bool,
}

#[derive(Deserialize)]
struct Hello {
    hello: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    profile: String,
    /// Absent from an older engine: an all-zero box means no preference, and
    /// that member is laid out the way it always was.
    #[serde(default)]
    win: WindowBox,
    /// Absent from an older engine, which is then never sent `{"quit":true}`.
    #[serde(default)]
    quit: bool,
    /// Absent from v1 engines (`None`); v2+ engines advertise `Some(2)`.
    #[serde(default)]
    protocol_version: Option<u32>,
    /// Capability tokens advertised by the engine (e.g. `["rpc-v2"]`).
    #[serde(default)]
    capabilities: Vec<String>,
}

/// The size a member's window may be. Reported by the browser: only it knows
/// the screen the profile claims and whether that profile is a handset.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct WindowBox {
    /// The size the window came up at, in DIP.
    #[serde(default)]
    pub w: i32,
    #[serde(default)]
    pub h: i32,
    /// The screen the profile claims — the OS refuses anything larger.
    #[serde(default)]
    pub max_w: i32,
    #[serde(default)]
    pub max_h: i32,
    /// A handset: its page area IS its screen, so it cannot be resized at all.
    #[serde(default)]
    pub fixed: bool,
}

impl WindowBox {
    /// Size for a slot `cap` wide and tall: never past the claimed screen (the
    /// OS refuses that, which left gaps in a phone fleet), and a handset is fixed.
    fn size_for(&self, cap_w: i32, cap_h: i32) -> (i32, i32) {
        if self.w <= 0 || self.h <= 0 {
            return (cap_w.max(1), cap_h.max(1));
        }
        if self.fixed {
            return (self.w, self.h);
        }
        let ceil_w = if self.max_w > 0 { self.max_w } else { self.w };
        let ceil_h = if self.max_h > 0 { self.max_h } else { self.h };
        (cap_w.clamp(1, ceil_w), cap_h.clamp(1, ceil_h))
    }
}

/// How to lay the group's windows out on screen.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// Side by side in one row. Best for two or three.
    Row,
    /// As square a grid as the count allows.
    Grid,
    /// Overlapping, offset down-right; every title bar stays clickable.
    Cascade,
}

/// A mirrored v1 action: a JSON object naming its type in "t".
/// Any v2 RPC packet (`v == 2`, or carrying `id` alongside `method`/`ok`/`result`/`error`)
/// is explicitly rejected so RPC traffic never fans out to sync group peers.
fn is_action_value(val: &serde_json::Value) -> bool {
    let Some(m) = val.as_object() else {
        return false;
    };
    if is_v2_rpc_object(m) {
        return false;
    }
    m.contains_key("t")
}

fn is_v2_rpc_object(m: &serde_json::Map<String, serde_json::Value>) -> bool {
    if m.get("v").and_then(|v| v.as_u64()) == Some(2) {
        return true;
    }
    m.contains_key("id")
        && (m.contains_key("method")
            || m.contains_key("ok")
            || m.contains_key("result")
            || m.contains_key("error"))
}

#[cfg(test)]
fn is_action(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| is_action_value(&v))
}

fn normalize_rpc_id(id: &serde_json::Value) -> Option<String> {
    match id {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Some(u.to_string())
            } else {
                n.as_i64().map(|i| i.to_string())
            }
        }
        _ => None,
    }
}

fn parse_rpc_reply(m: &serde_json::Map<String, serde_json::Value>) -> Option<(String, RpcReply)> {
    // Only incoming replies (must have `id` and not `method`, and at least one reply field).
    if m.contains_key("method") {
        return None;
    }
    if !(m.contains_key("ok") || m.contains_key("result") || m.contains_key("error")) {
        return None;
    }
    let id = m.get("id").and_then(normalize_rpc_id)?;
    let error = m.get("error").and_then(|e| {
        if e.is_null() {
            return None;
        }
        let obj = e.as_object()?;
        let code = match obj.get("code") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            Some(other) if !other.is_null() => other.to_string(),
            _ => "RPC_ERROR".to_string(),
        };
        let message = obj
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| e.to_string());
        Some(RpcError { code, message })
    });
    let ok = m
        .get("ok")
        .and_then(|v| v.as_bool())
        .unwrap_or(error.is_none());
    let result = m
        .get("result")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    Some((id, RpcReply { ok, result, error }))
}

impl Bus {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Binds an ephemeral loopback port and accepts. Loopback only — this
    /// carries the operator's keystrokes.
    pub async fn start(token: String) -> Result<Arc<Bus>> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("bind sync bus")?;
        let port = listener.local_addr()?.port();
        let bus = Arc::new(Bus {
            port,
            token,
            state: Arc::new(Mutex::new(State::default())),
        });
        let accept_bus = bus.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let b = accept_bus.clone();
                        tokio::spawn(async move { b.serve(stream).await });
                    }
                    Err(e) => {
                        eprintln!("[bus] accept failed: {e}");
                        return;
                    }
                }
            }
        });
        Ok(bus)
    }

    async fn serve(self: Arc<Self>, stream: TcpStream) {
        // Nagle would hold a keystroke back waiting for company.
        let _ = stream.set_nodelay(true);
        let (read_half, mut write_half) = stream.into_split();
        let mut lines = BufReader::new(read_half).lines();

        // Greeting first: loopback is not authorisation, any local process can
        // connect, so the token is what proves this launcher started it.
        let Ok(Some(first)) = lines.next_line().await else {
            return;
        };
        let Ok(hello) = serde_json::from_str::<Hello>(&first) else {
            return;
        };
        if hello.token != self.token {
            eprintln!("[bus] rejected a connection with a bad token");
            return;
        }
        let group = hello.hello;

        let (tx, mut rx) = mpsc::channel::<String>(MEMBER_OUTBOUND_CAPACITY);
        // This window's own line back, for answers meant for it alone.
        let own = tx.clone();
        let id = {
            let mut st = self.lock_state();
            st.next_id += 1;
            let id = st.next_id;
            st.groups.entry(group.clone()).or_default().push(Member {
                id,
                profile: hello.profile.clone(),
                excluded: false,
                win: hello.win,
                quits: hello.quit,
                protocol_version: hello.protocol_version,
                capabilities: hello.capabilities,
                tx,
            });
            // A member joining a suspended group must not start acting.
            if *st.paused.get(&group).unwrap_or(&false) {
                if let Some(members) = st.groups.get(&group) {
                    if let Some(m) = members.iter().find(|m| m.id == id) {
                        let _ = m.try_send("{\"suspended\":true}\n".to_string());
                    }
                }
            }
            id
        };

        // Re-place every member, not just the newcomer: slots depend on the count.
        let replay = self.lock_state().arranged.get(&group).copied();
        if let Some((layout, area)) = replay {
            self.arrange(&group, layout, area);
        }

        let writer = tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if write_half.write_all(line.as_bytes()).await.is_err() {
                    return;
                }
            }
        });

        while let Ok(Some(line)) = lines.next_line().await {
            if line.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            // "Change IP" in the browser (#162): done here, answered to that window alone.
            if val.get("change_ip").and_then(|c| c.as_bool()) == Some(true) {
                let profile = hello.profile.clone();
                let own = own.clone();
                tokio::spawn(async move {
                    let answer = crate::launch::change_ip_from_browser(&profile).await;
                    let _ = try_send_member(&own, &profile, id, format!("{answer}\n"));
                });
                continue;
            }
            // A helper report is for the launcher, not for the group: it
            // describes one page in one window.
            if let Some(h) = val.get("helper") {
                let moved = {
                    let mut st = self.lock_state();
                    let was = st.helper.insert(hello.profile.clone(), h.clone());
                    was.map(|w| Self::helper_key(&w)) != Some(Self::helper_key(h))
                };
                // A page that reflows reports the same kinds again: only a new offer is told.
                if moved {
                    helper_moved();
                }
                continue;
            }
            // Correlated v2 RPC reply from this member: deliver strictly to the matching waiter.
            if let Some(obj) = val.as_object() {
                if let Some((rpc_id, reply)) = parse_rpc_reply(obj) {
                    let tx = self.lock_state().pending_rpc.remove(&(id, rpc_id));
                    if let Some(tx) = tx {
                        let _ = tx.send(reply);
                    }
                    continue;
                }
            }
            // Only actions go to the group. Anything else would reach every other member as an
            // instruction from the panel, and every lone browser shares the "default" group.
            if is_action_value(&val) {
                self.fan_out(&group, id, &line);
            }
        }

        // EOF: the browser closed or died. No heartbeats, no stale entries.
        let (offer_gone, aborted_rpcs) = {
            let mut st = self.lock_state();
            if let Some(members) = st.groups.get_mut(&group) {
                members.retain(|m| m.id != id);
                if members.is_empty() {
                    st.groups.remove(&group);
                }
            }
            let keys: Vec<(u64, String)> = st
                .pending_rpc
                .keys()
                .filter(|(m_id, _)| *m_id == id)
                .cloned()
                .collect();
            let mut aborted = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(tx) = st.pending_rpc.remove(&k) {
                    aborted.push(tx);
                }
            }
            // The window is gone, so its offer goes with it; unless the browser is still here on
            // a newer connection, as after it greeted again for a new group.
            let gone = !st.groups.values().flatten().any(|m| m.profile == hello.profile)
                && st.helper.remove(&hello.profile).is_some();
            (gone, aborted)
        };
        for tx in aborted_rpcs {
            let _ = tx.send(RpcReply {
                ok: false,
                result: serde_json::Value::Null,
                error: Some(RpcError {
                    code: "DISCONNECTED".to_string(),
                    message: format!(
                        "browser member {id} disconnected for profile '{}'",
                        hello.profile
                    ),
                }),
            });
        }
        if offer_gone {
            helper_moved();
        }
        writer.abort();
    }

    fn fan_out(&self, group: &str, from: u64, line: &str) {
        let mut st = self.lock_state();
        if *st.paused.get(group).unwrap_or(&false) {
            return;
        }
        st.driving.insert(group.to_string(), from);
        let Some(members) = st.groups.get(group) else {
            return;
        };
        // An excluded window neither sends nor receives.
        if members.iter().any(|m| m.id == from && m.excluded) {
            return;
        }
        let framed = format!("{line}\n");
        for m in members {
            // Never back to the sender — that is the echo to avoid.
            if m.id != from && !m.excluded {
                let _ = m.try_send(framed.clone());
            }
        }
    }

    /// Lays the group's windows out inside `area` (the usable screen). The
    /// launcher assigns slots; each window then moves itself — moving them from
    /// here would need an Accessibility grant on macOS.
    pub fn arrange(&self, group: &str, layout: Layout, area: (i32, i32, i32, i32)) {
        let mut st = self.lock_state();
        st.arranged.insert(group.to_string(), (layout, area));
        let Some(members) = st.groups.get(group) else {
            return;
        };
        let n = members.len();
        if n == 0 {
            return;
        }
        let (ax, ay, aw, ah) = area;

        // Level the heights first: desktop profiles claim different screens, so
        // untouched they make a ragged row. Handsets cannot resize, so no vote.
        let flexible: Vec<&Member> = members.iter().filter(|m| !m.win.fixed).collect();
        let level_h = flexible
            .iter()
            .map(|m| {
                let ceil = if m.win.max_h > 0 { m.win.max_h } else { m.win.h };
                if ceil > 0 { ceil } else { ah }
            })
            .min()
            .unwrap_or(ah)
            .min(ah);

        let cols = match layout {
            Layout::Row => n,
            Layout::Grid => (n as f64).sqrt().ceil() as usize,
            Layout::Cascade => n,
        };
        let rows = match layout {
            Layout::Cascade => 1,
            _ => n.div_ceil(cols.max(1)),
        };

        // Sizes first: a row cannot be packed before its widths are known.
        let sizes: Vec<(i32, i32)> = members
            .iter()
            .map(|m| {
                let cap_w = match layout {
                    Layout::Cascade => aw * 3 / 4,
                    _ => aw / cols.max(1) as i32,
                };
                let cap_h = match layout {
                    Layout::Cascade => ah * 3 / 4,
                    _ => (ah / rows.max(1) as i32).min(level_h),
                };
                m.win.size_for(cap_w, cap_h)
            })
            .collect();

        // Packed left to right at their own size, wrapping when the next will
        // not fit; scaling one down would ask for a size the device cannot make.
        let mut placed: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(n);
        match layout {
            Layout::Cascade => {
                let step = 32.min(ah / (n as i32 + 1).max(1));
                for (i, (w, h)) in sizes.iter().enumerate() {
                    placed.push((ax + step * i as i32, ay + step * i as i32, *w, *h));
                }
            }
            _ => {
                let mut x = ax;
                let mut y = ay;
                let mut row_h = 0;
                for (w, h) in &sizes {
                    if x > ax && x + w > ax + aw {
                        x = ax;
                        y += row_h;
                        row_h = 0;
                    }
                    placed.push((x, y, *w, *h));
                    x += w;
                    row_h = row_h.max(*h);
                }
                // A single row wider than the screen: overlap evenly so every
                // title bar stays reachable instead of the tail hanging off.
                let total: i32 = sizes.iter().map(|(w, _)| *w).sum();
                if rows == 1 && total > aw && n > 1 {
                    let step = (aw - sizes[n - 1].0).max(0) / (n as i32 - 1);
                    for (i, slot) in placed.iter_mut().enumerate() {
                        slot.0 = ax + step * i as i32;
                        slot.1 = ay;
                    }
                }
            }
        }

        for (m, (x, y, w, h)) in members.iter().zip(placed) {
            let line = format!(
                "{{\"bounds\":{{\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{h}}},\"activate\":true}}\n"
            );
            let _ = m.try_send(line);
        }
    }

    /// Asks every window to close — a browser asked to close writes out its
    /// session and cookies; a killed process does not.
    pub fn stop(&self, group: &str) {
        let st = self.lock_state();
        if let Some(members) = st.groups.get(group) {
            for m in members {
                let _ = m.try_send("{\"close\":true}\n".to_string());
            }
        }
    }

    /// What the page helper last found in `profile`, if anything.
    pub fn helper_fields(&self, profile: &str) -> Option<serde_json::Value> {
        self.lock_state().helper.get(profile).cloned()
    }

    /// The kinds on offer, comparable between reports. Kinds, not positions —
    /// a page that reflows on scroll is still the same offer.
    fn helper_key(fields: &serde_json::Value) -> String {
        let Some(list) = fields.get("fields").and_then(|f| f.as_array()) else {
            return String::new();
        };
        let mut kinds: Vec<&str> = list
            .iter()
            .filter_map(|f| f.get("kind").and_then(|k| k.as_str()))
            .collect();
        kinds.sort_unstable();
        kinds.join(",")
    }

    /// The operator closed the panel. Remember what it was offering.
    pub fn helper_dismiss(&self, profile: &str) {
        {
            let mut st = self.lock_state();
            let key = st.helper.get(profile).map(Self::helper_key).unwrap_or_default();
            st.helper_dismissed.insert(profile.to_string(), key);
        }
        helper_moved();
    }

    /// Every profile with something fillable on screen. `triggers` narrows it to
    /// the kinds wanted (empty = all); filtered here so the setting is live.
    pub fn helper_profiles(&self, triggers: &[String]) -> Vec<String> {
        let st = self.lock_state();
        st.helper
            .iter()
            .filter(|(profile, v)| {
                // Dismissed and still the same offer. A different step asks for
                // different kinds and so comes back on its own.
                if st.helper_dismissed.get(*profile) == Some(&Self::helper_key(*v)) {
                    return false;
                }
                let Some(fields) = v.get("fields").and_then(|f| f.as_array()) else {
                    return false;
                };
                fields.iter().any(|f| {
                    let kind = f.get("kind").and_then(|k| k.as_str()).unwrap_or("");
                    triggers.is_empty() || triggers.iter().any(|t| t == kind)
                })
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Tells every window in a group to fill: a command each, so each fills with
    /// its own person. Returns how many were told.
    pub fn fill_group(&self, group: &str) -> usize {
        let st = self.lock_state();
        let Some(members) = st.groups.get(group) else {
            return 0;
        };
        let mut told = 0;
        for m in members {
            if !m.excluded && m.try_send("{\"fill\":true}\n".to_string()) {
                told += 1;
            }
        }
        told
    }

    /// Which group a profile belongs to, if any.
    pub fn group_of(&self, profile: &str) -> Option<String> {
        let st = self.lock_state();
        for (group, members) in &st.groups {
            if members.iter().any(|m| m.profile == profile) {
                return Some(group.clone());
            }
        }
        None
    }

    /// Whether a connected browser for `profile` supports v2 correlated RPC.
    #[allow(dead_code)]
    pub fn supports_rpc(&self, profile: &str) -> bool {
        let st = self.lock_state();
        st.groups
            .values()
            .flatten()
            .any(|m| m.profile == profile && m.supports_rpc())
    }

    /// Sends a correlated v2 RPC request to the newest `rpc-v2`-capable member for
    /// `profile` and awaits its matching response up to `timeout`.
    #[allow(dead_code)]
    pub async fn rpc(
        &self,
        profile: &str,
        tab_id: Option<&str>,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value> {
        let (member_id, req_id, rx_reply) = {
            let mut st = self.lock_state();
            let target = st
                .groups
                .values()
                .flatten()
                .filter(|m| m.profile == profile && m.supports_rpc())
                .max_by_key(|m| m.id)
                .ok_or_else(|| anyhow!("no rpc-v2 member connected for profile '{profile}'"))?;
            let member_id = target.id;
            let member_tx = target.tx.clone();

            st.next_rpc_id += 1;
            let req_id = st.next_rpc_id.to_string();
            let payload = serde_json::to_string(&RpcRequest {
                id: &req_id,
                tab_id,
                method,
                params: &params,
            })
            .context("serialize rpc request")?;

            let (tx_reply, rx_reply) = oneshot::channel();
            st.pending_rpc
                .insert((member_id, req_id.clone()), tx_reply);

            if let Err(e) = member_tx.try_send(format!("{payload}\n")) {
                st.pending_rpc.remove(&(member_id, req_id));
                return Err(match e {
                    mpsc::error::TrySendError::Full(_) => anyhow!(
                        "outbound queue full for member {member_id} for profile '{profile}' while sending rpc '{method}'"
                    ),
                    mpsc::error::TrySendError::Closed(_) => anyhow!(
                        "failed to send rpc '{method}' to disconnected member {member_id} for profile '{profile}'"
                    ),
                });
            }
            (member_id, req_id, rx_reply)
        };

        match tokio::time::timeout(timeout, rx_reply).await {
            Ok(Ok(reply)) => {
                if reply.ok {
                    Ok(reply.result)
                } else if let Some(err) = reply.error {
                    Err(anyhow!(
                        "rpc '{method}' failed ({}): {}",
                        err.code,
                        err.message
                    ))
                } else {
                    Err(anyhow!("rpc '{method}' failed with ok=false"))
                }
            }
            Ok(Err(_closed)) => {
                self.lock_state()
                    .pending_rpc
                    .remove(&(member_id, req_id));
                Err(anyhow!(
                    "rpc '{method}' aborted: member {member_id} closed for profile '{profile}'"
                ))
            }
            Err(_elapsed) => {
                self.lock_state()
                    .pending_rpc
                    .remove(&(member_id, req_id));
                Err(anyhow!(
                    "rpc '{method}' timed out after {}ms for profile '{profile}'",
                    timeout.as_millis()
                ))
            }
        }
    }

    /// Asks one profile's browser to quit as its Quit menu does, cookies written out.
    /// False when that browser is not on the bus (an engine without the quit joins it only
    /// with the helper or a group).
    pub fn close(&self, profile: &str) -> bool {
        let st = self.lock_state();
        let mut sent = false;
        for m in st.groups.values().flatten().filter(|m| m.profile == profile) {
            sent |= m.try_send("{\"close\":true}\n".to_string());
        }
        sent
    }

    /// Whether one profile's browser is on the bus and said it knows `{"quit":true}`.
    pub fn quits(&self, profile: &str) -> bool {
        let st = self.lock_state();
        st.groups.values().flatten().any(|m| m.profile == profile && m.quits)
    }

    /// Stop's ask: quits one profile's browser as `close` does, but past a "Leave site?"
    /// prompt. Only to an engine that said it knows it; false when none on the bus did.
    pub fn quit(&self, profile: &str) -> bool {
        let st = self.lock_state();
        let mut sent = false;
        for m in st.groups.values().flatten().filter(|m| m.profile == profile && m.quits) {
            sent |= m.try_send("{\"quit\":true}\n".to_string());
        }
        sent
    }

    /// Tells one profile's window to fill what its helper found.
    pub fn fill(&self, profile: &str) {
        let st = self.lock_state();
        for members in st.groups.values() {
            for m in members {
                if m.profile == profile {
                    let _ = m.try_send("{\"fill\":true}\n".to_string());
                }
            }
        }
    }

    /// Brings one profile's window to the front, with the keyboard.
    ///
    /// Asked of the browser rather than done from here: on macOS moving or
    /// raising another application's window needs an Accessibility grant,
    /// and the window belongs to the browser anyway. Returns whether anything
    /// was listening, so the caller can say so when nothing was.
    pub fn focus(&self, profile: &str) -> bool {
        let st = self.lock_state();
        let mut sent = false;
        for members in st.groups.values() {
            for m in members {
                if m.profile == profile {
                    if m.try_send("{\"focus\":true}\n".to_string()) {
                        sent = true;
                    }
                }
            }
        }
        sent
    }

    pub fn set_excluded(&self, group: &str, profile: &str, excluded: bool) {
        let mut st = self.lock_state();
        if let Some(members) = st.groups.get_mut(group) {
            for m in members.iter_mut() {
                if m.profile == profile {
                    m.excluded = excluded;
                    // Tell the window too, so it stops performing.
                    let _ = m.try_send(format!("{{\"suspended\":{excluded}}}\n"));
                }
            }
        }
    }

    pub fn status(&self, group: &str) -> GroupStatus {
        let st = self.lock_state();
        let driving = st.driving.get(group).copied().unwrap_or(0);
        GroupStatus {
            group: group.to_string(),
            members: st
                .groups
                .get(group)
                .map(|ms| {
                    ms.iter()
                        .map(|m| MemberStatus {
                            profile: m.profile.clone(),
                            excluded: m.excluded,
                            driving: m.id == driving,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            paused: *st.paused.get(group).unwrap_or(&false),
        }
    }

    /// Suspends or resumes a whole group at once.
    pub fn set_paused(&self, group: &str, paused: bool) {
        let mut st = self.lock_state();
        st.paused.insert(group.to_string(), paused);
        if let Some(members) = st.groups.get(group) {
            let line = format!("{{\"suspended\":{paused}}}\n");
            for m in members {
                let _ = m.try_send(line.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn connect_member(
        bus: &Bus,
        hello: serde_json::Value,
    ) -> (
        tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
        tokio::net::tcp::OwnedWriteHalf,
    ) {
        let stream = TcpStream::connect(("127.0.0.1", bus.port)).await.unwrap();
        let (read_half, mut write_half) = stream.into_split();
        let mut line = serde_json::to_string(&hello).unwrap();
        line.push('\n');
        write_half.write_all(line.as_bytes()).await.unwrap();
        (BufReader::new(read_half), write_half)
    }

    async fn read_json_line(
        reader: &mut tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> serde_json::Value {
        let mut buf = String::new();
        let n = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut buf))
            .await
            .expect("timed out reading line from bus")
            .expect("read error");
        assert!(n > 0, "unexpected EOF reading line from bus");
        serde_json::from_str(buf.trim_end()).unwrap()
    }

    async fn wait_for_rpc_support(bus: &Bus, profile: &str, expected: bool) {
        for _ in 0..50 {
            if bus.supports_rpc(profile) == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(bus.supports_rpc(profile), expected);
    }

    #[test]
    fn only_an_object_naming_its_type_is_an_action() {
        assert!(is_action(r#"{"t":"mouse","n":1}"#));
        for line in [
            r#"{"quit":true}"#,
            r#"{"close":true,"x":"\"t\":1"}"#,
            r#"["t"]"#,
            "t",
            "",
            // v2 RPC envelopes must NEVER be treated as fan-out actions, even if "t" is present.
            r#"{"v":2,"t":"mouse"}"#,
            r#"{"id":1,"method":"nav.goto","params":{"url":"http://127.0.0.1"},"t":"mouse"}"#,
            r#"{"id":"req-1","ok":true,"result":{},"t":"mouse"}"#,
            r#"{"id":7,"ok":false,"error":{"code":"ERR","message":"boom"}}"#,
            r#"{"v":2,"id":"9","result":{"ok":1}}"#,
        ] {
            assert!(!is_action(line), "{line}");
        }
    }

    #[tokio::test]
    async fn v1_hello_and_action_fanout_remain_compatible() {
        let bus = Bus::start("tok-v1".into()).await.unwrap();
        let (mut r1, mut w1) = connect_member(
            &bus,
            serde_json::json!({"hello": "g1", "token": "tok-v1", "profile": "p1"}),
        )
        .await;
        let (mut r2, _w2) = connect_member(
            &bus,
            serde_json::json!({"hello": "g1", "token": "tok-v1", "profile": "p2"}),
        )
        .await;

        // Wait until both members are registered.
        for _ in 0..50 {
            if bus.status("g1").members.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(bus.status("g1").members.len(), 2);
        assert!(!bus.supports_rpc("p1"));
        assert!(!bus.supports_rpc("p2"));

        // v1 action fans out to peer, not echoed to sender.
        w1.write_all(b"{\"t\":\"click\",\"x\":42,\"y\":84}\n")
            .await
            .unwrap();
        let msg = read_json_line(&mut r2).await;
        assert_eq!(msg["t"], "click");
        assert_eq!(msg["x"], 42);

        // v2-looking packet sent by a v1 member must NOT fan out.
        w1.write_all(b"{\"id\":\"x\",\"method\":\"nav.goto\",\"t\":\"fake\"}\n")
            .await
            .unwrap();
        w1.write_all(b"{\"t\":\"after\"}\n").await.unwrap();
        let next = read_json_line(&mut r2).await;
        assert_eq!(next["t"], "after");

        assert!(tokio::time::timeout(Duration::from_millis(40), r1.read_line(&mut String::new())).await.is_err());
    }

    #[tokio::test]
    async fn v2_rpc_concurrent_out_of_order_string_and_int_ids() {
        let bus = Bus::start("tok-v2".into()).await.unwrap();
        let (mut r, mut w) = connect_member(
            &bus,
            serde_json::json!({
                "hello": "default",
                "token": "tok-v2",
                "profile": "p-v2",
                "protocol_version": 2,
                "capabilities": ["rpc-v2"]
            }),
        )
        .await;
        wait_for_rpc_support(&bus, "p-v2", true).await;

        let bus_a = bus.clone();
        let call_a = tokio::spawn(async move {
            bus_a
                .rpc(
                    "p-v2",
                    Some("tab-1"),
                    "nav.goto",
                    serde_json::json!({"url": "http://127.0.0.1/a"}),
                    Duration::from_secs(2),
                )
                .await
        });

        let req_a = read_json_line(&mut r).await;
        assert_eq!(req_a["method"], "nav.goto");
        assert_eq!(req_a["tab_id"], "tab-1");

        let bus_b = bus.clone();
        let call_b = tokio::spawn(async move {
            bus_b
                .rpc(
                    "p-v2",
                    None,
                    "dom.query",
                    serde_json::json!({"selector": "h1"}),
                    Duration::from_secs(2),
                )
                .await
        });

        let req_b = read_json_line(&mut r).await;
        assert_eq!(req_b["method"], "dom.query");
        assert!(req_b.get("tab_id").is_none());

        // Reply to B first using string id and optional "v": 2.
        let reply_b = serde_json::json!({
            "v": 2,
            "id": req_b["id"],
            "ok": true,
            "result": {"text": "Hello"}
        });
        w.write_all(format!("{reply_b}\n").as_bytes())
            .await
            .unwrap();

        // Reply to A second using integer id (normalized) and no "v" field.
        let int_id_a: u64 = req_a["id"].as_str().unwrap().parse().unwrap();
        let reply_a = serde_json::json!({
            "id": int_id_a,
            "ok": true,
            "result": {"url": "http://127.0.0.1/a", "status": 200}
        });
        w.write_all(format!("{reply_a}\n").as_bytes())
            .await
            .unwrap();

        let res_b = call_b.await.unwrap().unwrap();
        let res_a = call_a.await.unwrap().unwrap();
        assert_eq!(res_b["text"], "Hello");
        assert_eq!(res_a["status"], 200);
    }

    #[tokio::test]
    async fn v2_rpc_error_reply_and_timeout_cleanup() {
        let bus = Bus::start("tok-err".into()).await.unwrap();
        let (mut r, mut w) = connect_member(
            &bus,
            serde_json::json!({
                "hello": "default",
                "token": "tok-err",
                "profile": "p-err",
                "capabilities": ["rpc-v2"]
            }),
        )
        .await;
        wait_for_rpc_support(&bus, "p-err", true).await;

        // Error reply path.
        let bus_err = bus.clone();
        let fut = tokio::spawn(async move {
            bus_err
                .rpc(
                    "p-err",
                    Some("missing-tab"),
                    "tab.focus",
                    serde_json::json!({}),
                    Duration::from_secs(2),
                )
                .await
        });
        let req = read_json_line(&mut r).await;
        let err_reply = serde_json::json!({
            "id": req["id"],
            "ok": false,
            "error": {"code": "NO_SUCH_TAB", "message": "tab not found"}
        });
        w.write_all(format!("{err_reply}\n").as_bytes())
            .await
            .unwrap();
        let err = fut.await.unwrap().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("NO_SUCH_TAB"), "{msg}");
        assert!(msg.contains("tab not found"), "{msg}");
        assert!(bus.lock_state().pending_rpc.is_empty());

        // Timeout cleanup path: ignore request and verify pending_rpc drains.
        let res = bus
            .rpc(
                "p-err",
                None,
                "page.eval",
                serde_json::json!({}),
                Duration::from_millis(40),
            )
            .await;
        let timeout_err = res.unwrap_err().to_string();
        assert!(timeout_err.contains("timed out"), "{timeout_err}");
        assert!(bus.lock_state().pending_rpc.is_empty());
    }

    #[tokio::test]
    async fn v2_rpc_disconnect_fails_only_disconnected_member() {
        let bus = Bus::start("tok-iso".into()).await.unwrap();
        let (mut r_old, w_old) = connect_member(
            &bus,
            serde_json::json!({
                "hello": "g-iso",
                "token": "tok-iso",
                "profile": "p-iso",
                "capabilities": ["rpc-v2"]
            }),
        )
        .await;
        wait_for_rpc_support(&bus, "p-iso", true).await;

        // Start RPC on old member before newer member connects.
        let bus_old = bus.clone();
        let old_rpc = tokio::spawn(async move {
            bus_old
                .rpc(
                    "p-iso",
                    None,
                    "page.title",
                    serde_json::json!({}),
                    Duration::from_secs(5),
                )
                .await
        });
        let req_old = read_json_line(&mut r_old).await;
        assert_eq!(req_old["method"], "page.title");

        // Connect newer member for the SAME profile.
        let (mut r_new, mut w_new) = connect_member(
            &bus,
            serde_json::json!({
                "hello": "g-iso",
                "token": "tok-iso",
                "profile": "p-iso",
                "capabilities": ["rpc-v2"]
            }),
        )
        .await;
        for _ in 0..50 {
            if bus.status("g-iso").members.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(bus.status("g-iso").members.len(), 2);

        // New RPC routes to the newest member.
        let bus_new = bus.clone();
        let new_rpc = tokio::spawn(async move {
            bus_new
                .rpc(
                    "p-iso",
                    None,
                    "tab.list",
                    serde_json::json!({}),
                    Duration::from_secs(2),
                )
                .await
        });
        let req_new = read_json_line(&mut r_new).await;
        assert_eq!(req_new["method"], "tab.list");

        // Drop old member's connection (EOF): old RPC fails immediately, new member's RPC is untouched.
        drop(w_old);
        drop(r_old);
        let old_err = tokio::time::timeout(Duration::from_secs(1), old_rpc)
            .await
            .expect("old RPC did not fail promptly on EOF")
            .unwrap()
            .unwrap_err();
        assert!(old_err.to_string().contains("DISCONNECTED"), "{old_err}");

        // Newer member still supports RPC and completes its in-flight call cleanly.
        assert!(bus.supports_rpc("p-iso"));
        let reply_new = serde_json::json!({
            "id": req_new["id"],
            "ok": true,
            "result": {"tabs": ["t1"]}
        });
        w_new
            .write_all(format!("{reply_new}\n").as_bytes())
            .await
            .unwrap();
        let ok_new = new_rpc.await.unwrap().unwrap();
        assert_eq!(ok_new["tabs"], serde_json::json!(["t1"]));
        assert!(bus.lock_state().pending_rpc.is_empty());
    }

    #[test]
    fn bounded_outbound_queue_drops_excess_frames_for_slow_consumer() {
        let (tx, mut rx) = mpsc::channel::<String>(MEMBER_OUTBOUND_CAPACITY);
        for i in 0..MEMBER_OUTBOUND_CAPACITY {
            assert!(
                try_send_member(&tx, "p-slow", 1, format!("{{\"n\":{i}}}\n")),
                "frame {i} within capacity {MEMBER_OUTBOUND_CAPACITY} must succeed"
            );
        }
        // Capacity reached: excess frames are dropped immediately without blocking.
        for i in MEMBER_OUTBOUND_CAPACITY..(MEMBER_OUTBOUND_CAPACITY + 25) {
            assert!(
                !try_send_member(&tx, "p-slow", 1, format!("{{\"n\":{i}}}\n")),
                "frame {i} beyond capacity must be dropped"
            );
        }
        // First 512 frames remain intact in FIFO order.
        for i in 0..MEMBER_OUTBOUND_CAPACITY {
            let line = rx.try_recv().expect("queued frame must remain");
            assert_eq!(line, format!("{{\"n\":{i}}}\n"));
        }
        assert!(rx.try_recv().is_err());

        // Closed receiver also returns false without panicking.
        drop(rx);
        assert!(!try_send_member(&tx, "p-slow", 1, "{\"after\":true}\n".into()));
    }
}
