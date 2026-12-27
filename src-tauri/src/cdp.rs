//! A minimal CDP client: one live session per profile.
//!
//! Not a general library. It speaks exactly what the automation studio needs —
//! send a command and await its reply, and forward the events we subscribed to
//! into the UI as Tauri events.
//!
//! Compiled out with the `automation` feature; the whole file is one cfg.

#![cfg(feature = "automation")]

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

/// A frame of the live view, on its way to the canvas.
#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    pub profile_id: String,
    /// base64 JPEG, exactly as the browser sent it.
    pub data: String,
    /// CSS pixels of the page the frame covers, so a click on the canvas can
    /// be mapped back to a page point.
    pub width: f64,
    pub height: f64,
    pub offset_top: f64,
    pub page_scale: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type Notify = Arc<dyn Fn(String, Value) + Send + Sync>;

/// One open tab, as the browser reports it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Tab {
    /// The browser's target id.
    pub id: String,
    /// 1-based, in the order the tabs opened.
    pub index: usize,
    pub url: String,
    pub title: String,
    /// The tab whose page opened this one, when the browser says.
    pub opener: String,
    /// The one every page step goes to.
    pub active: bool,
    /// Order of appearance; higher is newer.
    pub seq: u64,
    /// Open when the launcher attached, or driven since; a new tab is not.
    pub seen: bool,
}

/// The open tabs and which were current before, so a closed one hands back.
#[derive(Debug, Default)]
struct Tabs {
    open: Vec<Tab>,
    last_seq: u64,
    /// Made current, oldest first.
    recent: Vec<String>,
    /// Closed: a late answer about one does not bring it back.
    gone: std::collections::HashSet<String>,
}

/// A page target a person would call a tab: not DevTools, not the browser's own bubbles, not a prerender.
fn is_tab(info: &Value) -> bool {
    let s = |k: &str| info.get(k).and_then(|x| x.as_str()).unwrap_or("");
    let url = s("url");
    s("type") == "page"
        && s("subtype").is_empty()
        && !url.starts_with("devtools://")
        && !url.contains(".top-chrome")
}

impl Tabs {
    /// Adds a tab or refreshes its address and title; true when it is new.
    fn upsert(&mut self, info: &Value, seen: bool) -> bool {
        let s = |k: &str| info.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let id = s("targetId");
        if id.is_empty() || self.gone.contains(&id) {
            return false;
        }
        if let Some(t) = self.open.iter_mut().find(|t| t.id == id) {
            if !is_tab(info) {
                return false;
            }
            t.url = s("url");
            t.title = s("title");
            return false;
        }
        if !is_tab(info) {
            return false;
        }
        self.last_seq += 1;
        self.open.push(Tab {
            id,
            index: 0,
            url: s("url"),
            title: s("title"),
            opener: s("openerId"),
            active: false,
            seq: self.last_seq,
            seen,
        });
        true
    }

    fn remove(&mut self, id: &str) {
        self.open.retain(|t| t.id != id);
        self.recent.retain(|t| t != id);
        self.gone.insert(id.to_string());
    }

    /// Made current: seen, and last in line to hand back to.
    fn touch(&mut self, id: &str) {
        self.recent.retain(|t| t != id);
        self.recent.push(id.to_string());
        if let Some(t) = self.open.iter_mut().find(|t| t.id == id) {
            t.seen = true;
        }
    }

    /// Where to carry on when `gone` goes: the tab current before it, else the newest other one.
    fn fallback(&self, gone: &str) -> Option<String> {
        let open = |id: &str| self.open.iter().any(|t| t.id == id);
        self.recent
            .iter()
            .rev()
            .find(|id| *id != gone && open(id))
            .cloned()
            .or_else(|| self.open.iter().rev().find(|t| t.id != gone).map(|t| t.id.clone()))
    }

    fn view(&self, active: Option<&str>) -> Vec<Tab> {
        self.open
            .iter()
            .enumerate()
            .map(|(i, t)| Tab { index: i + 1, active: Some(t.id.as_str()) == active, ..t.clone() })
            .collect()
    }
}

/// Which tab a step names. Empty parts are not asked about; text matches in any case.
#[derive(Debug, Default, Clone)]
pub struct TabQuery {
    pub index: Option<usize>,
    pub url: String,
    pub title: String,
}

impl TabQuery {
    pub fn is_empty(&self) -> bool {
        self.index.is_none() && self.url.trim().is_empty() && self.title.trim().is_empty()
    }

    pub fn matches(&self, tab: &Tab) -> bool {
        let has = |hay: &str, needle: &str| {
            let n = needle.trim();
            n.is_empty() || hay.to_lowercase().contains(&n.to_lowercase())
        };
        self.index.is_none_or(|i| i == tab.index) && has(&tab.url, &self.url) && has(&tab.title, &self.title)
    }
}

/// The first tab, in opening order, that the query names.
pub fn find_tab(tabs: &[Tab], q: &TabQuery) -> Option<Tab> {
    tabs.iter().find(|t| q.matches(t)).cloned()
}

/// The newest tab nothing has been to yet, whose address contains `url` when one is given.
pub fn newest_unseen(tabs: &[Tab], url: &str) -> Option<Tab> {
    let q = TabQuery { url: url.to_string(), ..Default::default() };
    tabs.iter().rev().find(|t| !t.seen && !t.active && q.matches(t)).cloned()
}

/// The newest tab that appeared after `seq`.
pub fn opened_after(tabs: &[Tab], seq: u64) -> Option<Tab> {
    tabs.iter().rev().find(|t| t.seq > seq && !t.active).cloned()
}

/// Top-frame navigation and load readiness observed purely from CDP `Page.*`
/// events (zero `Runtime.evaluate`, zero `DOM.enable`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageLoadState {
    pub top_frame_id: Option<String>,
    pub loader_id: Option<String>,
    pub url: String,
    /// True while a top-frame navigation/load has started and not yet finished.
    pub loading: bool,
    /// True once `Page.domContentEventFired` or top-frame `DOMContentLoaded` fired.
    pub dom_content_loaded: bool,
    /// True once `Page.loadEventFired`, top-frame `Page.frameStoppedLoading`, or
    /// top-frame `load` / `networkAlmostIdle` / `networkIdle` lifecycle fired.
    pub load_fired: bool,
    /// True once any top-frame loading/lifecycle/load event has arrived on this session.
    pub saw_event: bool,
    /// Monotonic counter bumped on each top-frame navigation or load transition.
    pub seq: u64,
}

impl PageLoadState {
    fn is_top_frame(&self, frame_id: Option<&str>) -> bool {
        match (self.top_frame_id.as_deref(), frame_id) {
            (Some(top), Some(id)) => top == id,
            (None, _) => true,
            (Some(_), None) => true,
        }
    }

    pub(crate) fn apply_event(&mut self, method: &str, params: &Value) {
        match method {
            "Page.frameStartedLoading" => {
                let fid = params.get("frameId").and_then(|v| v.as_str());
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
                self.seq += 1;
            }
            "Page.frameNavigated" => {
                let Some(frame) = params.get("frame") else { return };
                if frame.get("parentId").is_some() {
                    return;
                }
                if let Some(id) = frame.get("id").and_then(|v| v.as_str()) {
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
                if let Some(u) = frame.get("url").and_then(|v| v.as_str()) {
                    self.url = u.to_string();
                }
                self.saw_event = true;
                self.seq += 1;
            }
            "Page.domContentEventFired" => {
                self.dom_content_loaded = true;
                self.saw_event = true;
                self.seq += 1;
            }
            "Page.loadEventFired" => {
                self.dom_content_loaded = true;
                self.load_fired = true;
                self.loading = false;
                self.saw_event = true;
                self.seq += 1;
            }
            "Page.frameStoppedLoading" => {
                let fid = params.get("frameId").and_then(|v| v.as_str());
                if !self.is_top_frame(fid) {
                    return;
                }
                self.loading = false;
                self.load_fired = true;
                self.saw_event = true;
                self.seq += 1;
            }
            "Page.lifecycleEvent" => {
                let fid = params.get("frameId").and_then(|v| v.as_str());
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
                        self.seq += 1;
                    }
                    "DOMContentLoaded" => {
                        if self.loader_id.is_none() && loader.is_some() {
                            self.loader_id = loader;
                        }
                        self.dom_content_loaded = true;
                        self.saw_event = true;
                        self.seq += 1;
                    }
                    "load" | "networkAlmostIdle" | "networkIdle" => {
                        if self.loader_id.is_none() && loader.is_some() {
                            self.loader_id = loader;
                        }
                        self.dom_content_loaded = true;
                        self.load_fired = true;
                        self.loading = false;
                        self.saw_event = true;
                        self.seq += 1;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

struct Session {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next_id: AtomicU64,
    /// Target session for the page, once attached.
    page_session: Mutex<Option<String>>,
    /// The tab that session drives.
    page_target: Mutex<Option<String>>,
    /// Current tracked pointer coordinates `(x, y)` for this tab's page session.
    pointer_pos: Mutex<Option<(f64, f64)>>,
    /// Serializes pointer initialization and movement so concurrent steps cannot
    /// race `Motion.createPointer`.
    pointer_lock: tokio::sync::Mutex<()>,
    /// Top-frame load/lifecycle readiness for the active page session.
    page_load: Mutex<PageLoadState>,
    tabs: Mutex<Tabs>,
    /// The live view's screencast settings while it runs, so it moves with the tab.
    screencast: Mutex<Option<Value>>,
    /// One tab change at a time.
    switching: tokio::sync::Mutex<()>,
    /// One scoped DOM.enable..DOM.disable window at a time so concurrent callers
    /// cannot disable InspectorDOMAgent out from under each other.
    dom_lock: tokio::sync::Mutex<()>,
    /// Events the caller wanted, and tab changes.
    notify: Notify,
    /// Every event, by method name, for callers that need to wait for one.
    events: broadcast::Sender<String>,
    /// A run drives this browser: the studio does not attach to it as well.
    by_run: AtomicBool,
}

fn sessions() -> &'static Mutex<HashMap<String, Arc<Session>>> {
    static S: OnceLock<Mutex<HashMap<String, Arc<Session>>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get(profile_id: &str) -> Option<Arc<Session>> {
    sessions().lock().ok()?.get(profile_id).cloned()
}

pub fn is_attached(profile_id: &str) -> bool {
    get(profile_id).is_some()
}

/// Marks the session as a run's, until it is detached or its browser closes.
pub fn mark_run(profile_id: &str) {
    if let Some(s) = get(profile_id) {
        s.by_run.store(true, Ordering::Relaxed);
    }
}

/// A run drives this profile's browser now.
pub fn run_drives(profile_id: &str) -> bool {
    get(profile_id).is_some_and(|s| s.by_run.load(Ordering::Relaxed))
}

impl Session {
    /// Sends a command and waits for its reply. `session` routes it to a page
    /// target; None talks to the browser itself.
    async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| anyhow!("cdp lock poisoned"))?
            .insert(id, tx);

        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        self.out
            .send(Message::Text(msg.to_string()))
            .map_err(|_| anyhow!("cdp connection closed"))?;

        match tokio::time::timeout(std::time::Duration::from_secs(120), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(anyhow!(e)),
            Ok(Err(_)) => Err(anyhow!("cdp connection closed")),
            Err(_) => Err(anyhow!("{method} timed out")),
        }
    }

    fn page(&self) -> Option<String> {
        self.page_session.lock().ok()?.clone()
    }

    fn target(&self) -> Option<String> {
        self.page_target.lock().ok()?.clone()
    }

    fn tab_list(&self) -> Vec<Tab> {
        let active = self.target();
        self.tabs.lock().map(|t| t.view(active.as_deref())).unwrap_or_default()
    }

    fn tabs_changed(&self, why: &str, params: Value) {
        (self.notify)(why.to_string(), params);
    }

    /// Moves the page session to `target`: attaches to it, carries the screencast over,
    /// then lets go of the tab before, which keeps its page as it was.
    ///
    /// Deliberately does NOT enable `DOM` persistently: leaving `InspectorDOMAgent`
    /// active causes a 2.5x–5x `domTiming` slowdown caught by anti-bot detectors
    /// (e.g. `anti.bot` `st-aut = 90`). DOM queries enable and disable `DOM`
    /// transiently via [`with_dom`].
    async fn bind(&self, target: &str) -> Result<()> {
        let attached = self
            .call("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None)
            .await?;
        let sid = attached
            .get("sessionId")
            .and_then(|s| s.as_str())
            .ok_or_else(|| anyhow!("no sessionId from attachToTarget"))?
            .to_string();

        // Reset tracked load state before enabling Page events for the new session.
        if let Ok(mut pl) = self.page_load.lock() {
            *pl = PageLoadState::default();
        }
        let old = self.page_session.lock().map_err(|_| anyhow!("cdp lock poisoned"))?.replace(sid.clone());
        *self.page_target.lock().map_err(|_| anyhow!("cdp lock poisoned"))? = Some(target.to_string());

        let enable_res = self.call("Page.enable", json!({}), Some(&sid)).await;
        if let Err(err) = enable_res {
            if let Ok(mut ps) = self.page_session.lock() {
                *ps = old;
            }
            return Err(err);
        }
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = self
            .call("Page.setLifecycleEventsEnabled", json!({ "enabled": true }), Some(&sid))
            .await;
        if let Ok(tree) = self.call("Page.getFrameTree", json!({}), Some(&sid)).await {
            if let Some(frame) = tree.pointer("/frameTree/frame") {
                if let Ok(mut pl) = self.page_load.lock() {
                    if !pl.saw_event {
                        pl.top_frame_id = frame.get("id").and_then(|v| v.as_str()).map(str::to_string);
                        pl.loader_id = frame
                            .get("loaderId")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        pl.url = frame
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                    }
                }
            }
        }
        if let Ok(mut t) = self.tabs.lock() {
            t.touch(target);
        }
        let cast = self.screencast.lock().ok().and_then(|c| c.clone());
        if let Some(params) = cast {
            if let Some(o) = old.as_deref() {
                let _ = self.call("Page.stopScreencast", json!({}), Some(o)).await;
            }
            let _ = self.call("Page.startScreencast", params, Some(&sid)).await;
        }
        // Attached first, let go after: the browser's request sink follows the newest session.
        if let Some(o) = old.filter(|o| *o != sid) {
            let _ = self.call("Target.detachFromTarget", json!({ "sessionId": o }), None).await;
        }
        self.tabs_changed("Shardx.tabActivated", json!({ "targetId": target }));
        Ok(())
    }

    fn handle_target_crashed(&self, target_id: Option<&str>, session_id: Option<&str>) -> bool {
        let cur_target = self.target();
        let cur_session = self.page();
        let matches_target = target_id.is_some() && cur_target.as_deref() == target_id;
        let matches_session = session_id.is_some() && cur_session.as_deref() == session_id;
        let unscoped = target_id.is_none() && session_id.is_none();
        if matches_target || matches_session || unscoped {
            if let Ok(mut pl) = self.page_load.lock() {
                *pl = PageLoadState::default();
            }
            *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = None;
            true
        } else {
            false
        }
    }

    async fn with_dom<T, F, Fut>(self: &Arc<Self>, f: F) -> Result<T>
    where
        F: FnOnce(DomScope) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let _dom_turn = self.dom_lock.lock().await;
        let page_sid = match self.page() {
            Some(p) => p,
            None => self.recover().await?,
        };
        let guard = DomGuard::enter(self.clone(), page_sid.clone()).await?;
        let scope = DomScope { session: self.clone(), page_sid };
        let result = f(scope).await;
        guard.disable().await;
        result
    }

    /// The current tab went away on its own (a popup that closed itself): carry on in the one before it.
    async fn recover(&self) -> Result<String> {
        let _turn = self.switching.lock().await;
        if let Some(p) = self.page() {
            return Ok(p);
        }
        let gone = self.target().unwrap_or_default();
        let next = self
            .tabs
            .lock()
            .ok()
            .and_then(|t| t.fallback(&gone))
            .ok_or_else(|| anyhow!("no page attached"))?;
        self.bind(&next).await?;
        let _ = self.call("Target.activateTarget", json!({ "targetId": next }), None).await;
        self.page().ok_or_else(|| anyhow!("no page attached"))
    }
}

/// A run's attach to an already-running profile's first page; the session is marked as the run's.
/// `ws_url` comes from the launcher's own DevToolsActivePort read.
pub async fn attach<F>(profile_id: String, ws_url: String, on_frame: F) -> Result<()>
where
    F: Fn(Frame) + Send + Sync + 'static,
{
    attach_with(profile_id.clone(), ws_url, on_frame, |_, _| {}, |_, _| {}).await?;
    mark_run(&profile_id);
    Ok(())
}

pub async fn attach_with<F, N, E>(
    profile_id: String,
    ws_url: String,
    on_frame: F,
    on_nav: N,
    on_event: E,
) -> Result<()>
where
    F: Fn(Frame) + Send + Sync + 'static,
    N: Fn(String, String) + Send + Sync + 'static,
    // Any CDP event not handled specially above (method, params). The studio
    // uses it to surface Traffic.requestPaused for the request interceptor.
    E: Fn(String, Value) + Send + Sync + 'static,
{
    if is_attached(&profile_id) {
        return Ok(());
    }

    let (stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .with_context(|| format!("connect {ws_url}"))?;
    let (mut sink, mut source) = stream.split();

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

    let (events, _) = broadcast::channel::<String>(256);
    let notify: Notify = Arc::new(on_event);
    let session = Arc::new(Session {
        out: out_tx.clone(),
        pending: pending.clone(),
        next_id: AtomicU64::new(1),
        page_session: Mutex::new(None),
        page_target: Mutex::new(None),
        pointer_pos: Mutex::new(None),
        pointer_lock: tokio::sync::Mutex::new(()),
        page_load: Mutex::new(PageLoadState::default()),
        tabs: Mutex::new(Tabs::default()),
        screencast: Mutex::new(None),
        switching: tokio::sync::Mutex::new(()),
        dom_lock: tokio::sync::Mutex::new(()),
        notify: notify.clone(),
        events,
        by_run: AtomicBool::new(false),
    });

    tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
    });

    // Reader: replies go to whoever is waiting, events are dispatched.
    {
        let pending = pending.clone();
        let session = session.clone();
        let profile_id = profile_id.clone();
        let out_tx = out_tx.clone();
        let on_event = notify;
        tokio::spawn(async move {
            while let Some(Ok(msg)) = source.next().await {
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };

                if let Some(id) = v.get("id").and_then(|x| x.as_u64()) {
                    let slot = pending.lock().ok().and_then(|mut p| p.remove(&id));
                    if let Some(tx) = slot {
                        let reply = match v.get("error") {
                            Some(e) => Err(e
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or("cdp error")
                                .to_string()),
                            None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = tx.send(reply);
                    }
                    continue;
                }

                let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
                // The whole event, not just its name: a caller waiting on a
                // navigation needs the URL that arrived with it.
                let _ = session.events.send(text.clone());
                // A page event from a tab that is no longer the current one is not the operator's.
                let from = v.get("sessionId").and_then(|s| s.as_str());
                let current = from.is_none() || from.map(str::to_string) == session.page();

                if current && method.starts_with("Page.") {
                    let params = v.get("params").unwrap_or(&Value::Null);
                    if let Ok(mut pl) = session.page_load.lock() {
                        pl.apply_event(method, params);
                    }
                }

                match Some(method) {
                    Some("Page.screencastFrame") => {
                        let p = v.get("params").cloned().unwrap_or(Value::Null);
                        let sid = v.get("sessionId").and_then(|s| s.as_str());
                        // Ack FIRST and unconditionally. The browser allows
                        // two frames in flight and then stops sending; a
                        // stream that stalls after three frames is always a
                        // missing ack.
                        if let Some(ack) = p.get("sessionId") {
                            let mut m = json!({
                                "id": 0,
                                "method": "Page.screencastFrameAck",
                                "params": { "sessionId": ack },
                            });
                            if let Some(s) = sid {
                                m["sessionId"] = json!(s);
                            }
                            let _ = out_tx.send(Message::Text(m.to_string()));
                        }
                        if !current {
                            continue;
                        }
                        let md = p.get("metadata").cloned().unwrap_or(Value::Null);
                        let num = |k: &str| md.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
                        on_frame(Frame {
                            profile_id: profile_id.clone(),
                            data: p
                                .get("data")
                                .and_then(|d| d.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            width: num("deviceWidth"),
                            height: num("deviceHeight"),
                            offset_top: num("offsetTop"),
                            page_scale: {
                                let s = num("pageScaleFactor");
                                if s > 0.0 { s } else { 1.0 }
                            },
                            scroll_x: num("scrollOffsetX"),
                            scroll_y: num("scrollOffsetY"),
                        });
                    }
                    Some("Page.frameNavigated") => {
                        // Only the top frame: an iframe navigating is not
                        // something the operator did.
                        let frame = v
                            .get("params")
                            .and_then(|p| p.get("frame"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        if frame.get("parentId").is_none() && current {
                            if let Some(url) = frame.get("url").and_then(|u| u.as_str()) {
                                on_nav(profile_id.clone(), url.to_string());
                            }
                        }
                    }
                    Some("Target.detachedFromTarget") => {
                        // Only the current tab's session: a switch lets go of the one before on purpose.
                        let gone = v.pointer("/params/sessionId").and_then(|s| s.as_str());
                        let was_current = {
                            let mut g = session.page_session.lock().unwrap_or_else(|e| e.into_inner());
                            let hit = gone.is_none() || g.as_deref() == gone;
                            if hit {
                                *g = None;
                                *session.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            }
                            hit
                        };
                        if was_current {
                            let s = session.clone();
                            tokio::spawn(async move {
                                let _ = s.recover().await;
                            });
                        }
                    }
                    Some("Target.targetCreated") | Some("Target.targetInfoChanged") => {
                        let info = v.pointer("/params/targetInfo").cloned().unwrap_or(Value::Null);
                        let changed = match session.tabs.lock() {
                            Ok(mut t) => t.upsert(&info, false) || t.open.iter().any(|x| Some(x.id.as_str()) == info.get("targetId").and_then(|i| i.as_str())),
                            Err(_) => false,
                        };
                        if changed {
                            on_event(method.to_string(), v.get("params").cloned().unwrap_or(Value::Null));
                        }
                    }
                    Some("Target.targetDestroyed") => {
                        if let Some(id) = v.pointer("/params/targetId").and_then(|s| s.as_str()) {
                            if let Ok(mut t) = session.tabs.lock() {
                                t.remove(id);
                            }
                        }
                        on_event(method.to_string(), v.get("params").cloned().unwrap_or(Value::Null));
                    }
                    Some("Target.targetCrashed") => {
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        let target_id = params.get("targetId").and_then(|s| s.as_str());
                        session.handle_target_crashed(target_id, from);
                        on_event(method.to_string(), params);
                    }
                    _ => {
                        on_event(
                            method.to_string(),
                            v.get("params").cloned().unwrap_or(Value::Null),
                        );
                    }
                }
            }
            // The socket is gone; drop the session so a later attach reconnects.
            if let Ok(mut g) = sessions().lock() {
                g.remove(&profile_id);
            }
        });
    }

    // Tabs as they open and close, so a step can move between them.
    let pages_only = json!({ "discover": true, "filter": [{ "type": "page" }] });
    if session.call("Target.setDiscoverTargets", pages_only, None).await.is_err() {
        session.call("Target.setDiscoverTargets", json!({ "discover": true }), None).await?;
    }

    // Attach to the first page target. flatten:true makes the page reachable
    // over this same socket with a sessionId, so one connection serves both.
    let targets = session.call("Target.getTargets", json!({}), None).await?;
    let infos = targets.get("targetInfos").and_then(|t| t.as_array()).cloned().unwrap_or_default();
    // Every tab already open is known; only those that open later count as new.
    if let Ok(mut t) = session.tabs.lock() {
        for info in &infos {
            t.upsert(info, true);
        }
        for tab in t.open.iter_mut() {
            tab.seen = true;
        }
    }
    let page_target = infos
        .iter()
        .find(|t| is_tab(t))
        .and_then(|t| t.get("targetId").and_then(|x| x.as_str()))
        .ok_or_else(|| anyhow!("the profile has no page open"))?
        .to_string();
    session.bind(&page_target).await?;

    sessions()
        .lock()
        .map_err(|_| anyhow!("cdp lock poisoned"))?
        .insert(profile_id, session);
    Ok(())
}

pub fn detach(profile_id: &str) {
    if let Ok(mut g) = sessions().lock() {
        g.remove(profile_id);
    }
}

/// Sends a page-scoped command. Every automation action goes through here.
pub async fn page_call(profile_id: &str, method: &str, params: Value) -> Result<Value> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    if method == "Motion.destroyPointer" {
        let _ptr = s.pointer_lock.lock().await;
        *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let page = match s.page() {
            Some(p) => p,
            None => s.recover().await?,
        };
        return s.call(method, params, Some(&page)).await;
    }
    let page = match s.page() {
        Some(p) => p,
        None => s.recover().await?,
    };
    s.call(method, params, Some(&page)).await
}

fn pick_off_target(x: f64, y: f64, vw: f64, vh: f64) -> (f64, f64) {
    let vw = if vw.is_finite() && vw > 0.0 { vw } else { 1280.0 };
    let vh = if vh.is_finite() && vh > 0.0 { vh } else { 800.0 };
    let max_x = (vw - 1.0).max(1.0);
    let max_y = (vh - 1.0).max(1.0);
    let clamp_pt = |px: f64, py: f64| -> (f64, f64) { (px.clamp(1.0, max_x), py.clamp(1.0, max_y)) };
    let dist_ok = |ox: f64, oy: f64| -> bool {
        x.is_finite() && y.is_finite() && (x - ox).hypot(y - oy) >= 40.0
    };

    let (ox1, oy1) = clamp_pt(vw * 0.12, vh * 0.12);
    if dist_ok(ox1, oy1) {
        return (ox1, oy1);
    }
    let (ox2, oy2) = clamp_pt(vw * 0.85, vh * 0.85);
    if dist_ok(ox2, oy2) {
        return (ox2, oy2);
    }
    if !x.is_finite() || !y.is_finite() {
        return (ox1, oy1);
    }
    let corners = [(1.0, 1.0), (max_x, 1.0), (1.0, max_y), (max_x, max_y)];
    corners
        .into_iter()
        .max_by(|&(ax, ay), &(bx, by)| {
            let da = (x - ax).hypot(y - ay);
            let db = (x - bx).hypot(y - by);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or((ox1, oy1))
}

async fn viewport_dimensions(s: &Session, page: &str) -> (f64, f64) {
    if let Ok(m) = s.call("Page.getLayoutMetrics", json!({}), Some(page)).await {
        let v = m
            .get("cssVisualViewport")
            .or_else(|| m.get("visualViewport"))
            .or_else(|| m.get("cssLayoutViewport"))
            .or_else(|| m.get("layoutViewport"));
        if let Some(v) = v {
            let w = v.get("clientWidth").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let h = v.get("clientHeight").and_then(|x| x.as_f64()).unwrap_or(0.0);
            if w > 0.0 && h > 0.0 {
                return (w, h);
            }
        }
    }
    (1280.0, 800.0)
}

async fn ensure_pointer_locked(
    s: &Session,
    page: &str,
    target_x: f64,
    target_y: f64,
) -> Result<(f64, f64)> {
    if let Some(pos) = *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) {
        return Ok(pos);
    }
    let (vw, vh) = viewport_dimensions(s, page).await;
    let (ox, oy) = pick_off_target(target_x, target_y, vw, vh);
    s.call("Motion.createPointer", json!({ "x": ox, "y": oy }), Some(page))
        .await?;
    *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((ox, oy));
    Ok((ox, oy))
}

/// Returns the currently tracked pointer position for `profile_id`, if initialized.
pub fn pointer_pos(profile_id: &str) -> Option<(f64, f64)> {
    let s = get(profile_id)?;
    let pos = *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner());
    pos
}

/// Ensures the per-session `Motion` pointer exists (initialized off-target from `(x, y)`).
#[cfg(test)]
pub async fn ensure_pointer(profile_id: &str, x: f64, y: f64) -> Result<(f64, f64)> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    let _ptr = s.pointer_lock.lock().await;
    let page = match s.page() {
        Some(p) => p,
        None => s.recover().await?,
    };
    ensure_pointer_locked(&s, &page, x, y).await
}

/// Moves the per-session pointer smoothly to `(x, y)`, creating it once off-target
/// on the first pointer action for this tab session.
pub async fn glide_to(
    profile_id: &str,
    x: f64,
    y: f64,
    target_width: Option<f64>,
) -> Result<()> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    let _ptr = s.pointer_lock.lock().await;
    let page = match s.page() {
        Some(p) => p,
        None => s.recover().await?,
    };
    ensure_pointer_locked(&s, &page, x, y).await?;
    let mut params = json!({ "x": x, "y": y });
    if let Some(w) = target_width {
        params["targetWidth"] = json!(w);
    }
    s.call("Motion.glideTo", params, Some(&page)).await?;
    *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
    Ok(())
}

/// Drags the per-session pointer to `(x, y)` using `button`, creating it once off-target
/// if uninitialized.
pub async fn drag_to(
    profile_id: &str,
    x: f64,
    y: f64,
    button: &str,
    target_width: Option<f64>,
) -> Result<()> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    let _ptr = s.pointer_lock.lock().await;
    let page = match s.page() {
        Some(p) => p,
        None => s.recover().await?,
    };
    ensure_pointer_locked(&s, &page, x, y).await?;
    let mut params = json!({ "x": x, "y": y, "button": button });
    if let Some(w) = target_width {
        params["targetWidth"] = json!(w);
    }
    s.call("Motion.dragTo", params, Some(&page)).await?;
    *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
    Ok(())
}

/// The open tabs, in the order they opened.
pub fn tabs(profile_id: &str) -> Vec<Tab> {
    get(profile_id).map(|s| s.tab_list()).unwrap_or_default()
}

/// The same, asked of the browser now: a title change does not always arrive as an event.
pub async fn fresh_tabs(profile_id: &str) -> Vec<Tab> {
    let Some(s) = get(profile_id) else { return Vec::new() };
    if let Ok(v) = s.call("Target.getTargets", json!({}), None).await {
        let infos = v.get("targetInfos").and_then(|t| t.as_array()).cloned().unwrap_or_default();
        if let Ok(mut t) = s.tabs.lock() {
            for info in &infos {
                t.upsert(info, false);
            }
        }
    }
    s.tab_list()
}

/// The newest tab's place in the opening order, to tell a tab that opens after now.
pub fn tab_seq(profile_id: &str) -> u64 {
    get(profile_id).and_then(|s| s.tabs.lock().ok().map(|t| t.last_seq)).unwrap_or(0)
}

/// Makes `target_id` the current tab and brings it to the front. The tab left keeps its page.
pub async fn activate(profile_id: &str, target_id: &str) -> Result<()> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    if !s.tab_list().iter().any(|t| t.id == target_id) {
        return Err(anyhow!("that tab is no longer open"));
    }
    {
        let _turn = s.switching.lock().await;
        if s.target().as_deref() != Some(target_id) || s.page().is_none() {
            s.bind(target_id).await?;
        }
    }
    let _ = s.call("Target.activateTarget", json!({ "targetId": target_id }), None).await;
    Ok(())
}

/// Opens a tab in the browser's window at `url` and makes it the current one.
pub async fn open_tab(profile_id: &str, url: &str) -> Result<String> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    let made = s.call("Target.createTarget", json!({ "url": url }), None).await?;
    let id = made
        .get("targetId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("the browser opened no tab"))?
        .to_string();
    // The event may still be on its way; the tab is known either way, and not new to anyone.
    if let Ok(mut t) = s.tabs.lock() {
        if !t.open.iter().any(|x| x.id == id) {
            t.upsert(&json!({ "targetId": id, "type": "page", "url": url }), true);
        }
        t.touch(&id);
    }
    activate(profile_id, &id).await?;
    Ok(id)
}

/// Closes a tab. Closing the current one carries on in the tab current before it, which is returned.
pub async fn close_tab(profile_id: &str, target_id: &str) -> Result<Option<String>> {
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    let _turn = s.switching.lock().await;
    let current = s.target().as_deref() == Some(target_id);
    let next = s.tabs.lock().ok().and_then(|t| t.fallback(target_id));
    if current && next.is_none() {
        return Err(anyhow!("this is the browser's only tab, and closing it would close the browser"));
    }
    if current {
        // Nothing may use the session of a tab on its way out.
        if let Ok(mut g) = s.page_session.lock() {
            *g = None;
        }
        *s.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    s.call("Target.closeTarget", json!({ "targetId": target_id }), None).await?;
    if let Ok(mut t) = s.tabs.lock() {
        t.remove(target_id);
    }
    if !current {
        s.tabs_changed("Target.targetDestroyed", json!({ "targetId": target_id }));
        return Ok(s.target());
    }
    let next = next.unwrap_or_default();
    s.bind(&next).await?;
    let _ = s.call("Target.activateTarget", json!({ "targetId": next }), None).await;
    Ok(Some(next))
}

pub async fn start_screencast(profile_id: &str, max_width: u32, max_height: u32) -> Result<()> {
    let params = json!({
        "format": "jpeg",
        "quality": 60,
        "maxWidth": max_width,
        "maxHeight": max_height,
        "everyNthFrame": 1,
    });
    page_call(profile_id, "Page.startScreencast", params.clone()).await?;
    if let Some(s) = get(profile_id) {
        if let Ok(mut c) = s.screencast.lock() {
            *c = Some(params);
        }
    }
    Ok(())
}

pub async fn stop_screencast(profile_id: &str) -> Result<()> {
    if let Some(s) = get(profile_id) {
        if let Ok(mut c) = s.screencast.lock() {
            *c = None;
        }
    }
    page_call(profile_id, "Page.stopScreencast", json!({}))
        .await
        .map(|_| ())
}

/// What a right-click during recording resolved to.
#[derive(Debug, Clone, Serialize)]
pub struct Picked {
    /// A CSS selector that matches this element and nothing else, when one
    /// could be found. Empty means fall back to the point.
    pub selector: String,
    pub tag: String,
    /// Something readable for the step's label: the visible text, the
    /// placeholder, the name — whatever the element carries.
    pub label: String,
    pub x: f64,
    pub y: f64,
    /// Every candidate that was tried and how many nodes it matched. Shown in
    /// the UI when nothing unique was found, because "no selector" on its own
    /// is not something anyone can act on.
    pub tried: Vec<String>,
}

fn attr<'a>(attrs: &'a [Value], name: &str) -> Option<&'a str> {
    // The DOM agent sends attributes as a flat [name, value, name, value…].
    attrs
        .chunks(2)
        .find(|c| c.first().and_then(|k| k.as_str()) == Some(name))
        .and_then(|c| c.get(1))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
}

fn css_escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Marks a step into a shadow root. A CSS selector cannot cross that boundary,
/// so a piercing selector is a sequence of ordinary ones and this is the join.
pub const PIERCE: &str = " >>> ";

/// Paths built only from tag names and positions, for the many real elements
/// that carry no id, no name and no label — most buttons on most sites, and
/// every control in the browser's own pages.
///
/// Computed from ONE document dump rather than a walk of round trips: the DOM
/// agent only fills in `parentId` for nodes it has already pushed, so asking
/// about a node found by hit-test gives no ancestors at all.
///
/// Shadow roots are walked as well. Chrome's own pages — the new tab among
/// them — put everything inside them, and a path that stops at the boundary
/// finds nothing at all.
fn path_within(root: &Value, target: i64) -> Vec<String> {
    fn find(node: &Value, target: i64, trail: &mut Vec<String>) -> bool {
        // Position among siblings of the same tag, which is what nth-of-type
        // counts — not among all children.
        let empty = Vec::new();
        let kids = node
            .get("children")
            .and_then(|c| c.as_array())
            .unwrap_or(&empty);
        let mut seen: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for kid in kids {
            let Some(tag) = kid.get("localName").and_then(|l| l.as_str()) else {
                continue;
            };
            if tag.is_empty() {
                continue;
            }
            let n = seen.entry(tag.to_string()).or_insert(0);
            *n += 1;
            let step = format!("{tag}:nth-of-type({n})");
            trail.push(step);
            if kid.get("nodeId").and_then(|i| i.as_i64()) == Some(target) || find(kid, target, trail)
            {
                return true;
            }
            trail.pop();
        }

        // Into the shadow roots this node hosts.
        let roots = node
            .get("shadowRoots")
            .and_then(|c| c.as_array())
            .unwrap_or(&empty);
        for sr in roots {
            trail.push(PIERCE.trim().to_string());
            if sr.get("nodeId").and_then(|i| i.as_i64()) == Some(target) || find(sr, target, trail) {
                return true;
            }
            trail.pop();
        }
        false
    }

    let mut trail = Vec::new();
    if !find(root, target, &mut trail) {
        return Vec::new();
    }

    // Join, turning the boundary markers back into the piercing separator.
    let join = |parts: &[String]| -> String {
        let mut out = String::new();
        for part in parts {
            if part == ">>>" {
                out.push_str(PIERCE);
            } else {
                if !out.is_empty() && !out.ends_with(PIERCE) {
                    out.push_str(" > ");
                }
                out.push_str(part);
            }
        }
        out
    };

    // Shortest first, and the FULL path last.
    //
    // A bare tail is not a shorter version of the path — it is a descendant
    // pattern matched anywhere, so on a real page it hits dozens of subtrees
    // and the uniqueness check throws it away. Every one of these is still
    // verified before use, so offering the short ones costs nothing and wins a
    // sturdier selector when one of them genuinely is unique. A tail may not
    // begin part-way across a shadow boundary, so those are skipped.
    let mut out = Vec::new();
    for take in [2usize, 3, 4] {
        if trail.len() > take {
            let tail = &trail[trail.len() - take..];
            if tail.iter().any(|p| p == ">>>") {
                continue;
            }
            // Anchored at the last boundary, or it would search the wrong tree.
            if let Some(cut) = trail.iter().rposition(|p| p == ">>>") {
                if cut > trail.len() - take {
                    continue;
                }
                let mut parts = trail[..=cut].to_vec();
                parts.extend_from_slice(tail);
                out.push(join(&parts));
            } else {
                out.push(join(tail));
            }
        }
    }
    out.push(join(&trail));
    out.dedup();
    out
}

/// Everything up to and including the last shadow crossing on the way to this
/// node, or empty when it lives in the ordinary document.
fn shadow_prefix(root: &Value, target: i64) -> String {
    let full = match path_within(root, target).pop() {
        Some(p) => p,
        None => return String::new(),
    };
    match full.rfind(PIERCE.trim()) {
        Some(i) => format!("{}{PIERCE}", full[..i].trim_end()),
        None => String::new(),
    }
}

/// Latest top-frame load/lifecycle state observed from CDP `Page.*` events.
pub fn page_load_state(profile_id: &str) -> Option<PageLoadState> {
    let s = get(profile_id)?;
    s.page_load.lock().ok().map(|pl| pl.clone())
}

/// Ensures `DOM.disable` is always issued when a scoped DOM operation ends,
/// whether it returns `Ok`, returns `Err`, or is cancelled mid-flight.
struct DomGuard {
    session: Arc<Session>,
    page_sid: String,
    disabled: bool,
}

impl DomGuard {
    async fn enter(session: Arc<Session>, page_sid: String) -> Result<Self> {
        session.call("DOM.enable", json!({}), Some(&page_sid)).await?;
        Ok(Self { session, page_sid, disabled: false })
    }

    async fn disable(mut self) {
        self.disabled = true;
        let _ = self.session.call("DOM.disable", json!({}), Some(&self.page_sid)).await;
    }
}

impl Drop for DomGuard {
    fn drop(&mut self) {
        if !self.disabled {
            self.disabled = true;
            let msg = json!({
                "id": 0,
                "method": "DOM.disable",
                "params": {},
                "sessionId": self.page_sid,
            });
            let _ = self.session.out.send(Message::Text(msg.to_string()));
        }
    }
}

/// Scoped DOM handle active only inside [`with_dom`].
///
/// Any `nodeId` returned from `DOM.*` calls is only valid within this scope,
/// because `DOM.disable` immediately discards Blink's frontend node map.
pub struct DomScope {
    session: Arc<Session>,
    page_sid: String,
}

/// Rejects empty, whitespace-only, or hop-empty (`>>>`) selectors before touching
/// CDP `DOM.enable`.
pub(crate) fn validate_selector(selector: &str) -> Result<&str> {
    let trimmed = selector.trim();
    if trimmed.is_empty() || trimmed.split(">>>").all(|h| h.trim().is_empty()) {
        return Err(anyhow!("selector must not be empty"));
    }
    Ok(trimmed)
}

impl DomScope {
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.session.call(method, params, Some(&self.page_sid)).await
    }

    pub async fn query_piercing(&self, selector: &str) -> Result<Vec<i64>> {
        validate_selector(selector)?;
        let doc = self.call("DOM.getDocument", json!({ "depth": 0 })).await?;
        let root = doc
            .get("root")
            .and_then(|r| r.get("nodeId"))
            .and_then(|v| v.as_i64())
            .context("no document root")?;
        self.query_piercing_in(root, selector).await
    }

    pub async fn query_piercing_in(&self, root_id: i64, selector: &str) -> Result<Vec<i64>> {
        validate_selector(selector)?;
        let mut scope = vec![root_id];

        let hops: Vec<&str> = selector.split(">>>").map(|h| h.trim()).collect();
        for (i, hop) in hops.iter().enumerate() {
            if hop.is_empty() {
                continue;
            }
            let mut next = Vec::new();
            for node in &scope {
                let found = self
                    .call(
                        "DOM.querySelectorAll",
                        json!({ "nodeId": node, "selector": hop }),
                    )
                    .await;
                let Ok(found) = found else { continue };
                if let Some(ids) = found.get("nodeIds").and_then(|v| v.as_array()) {
                    next.extend(ids.iter().filter_map(|v| v.as_i64()));
                }
            }
            // Between hops, step through each match's shadow root.
            if i + 1 < hops.len() {
                let mut hosts = Vec::new();
                for node in &next {
                    let described = self
                        .call("DOM.describeNode", json!({ "nodeId": node }))
                        .await;
                    let Ok(described) = described else { continue };
                    if let Some(roots) = described
                        .get("node")
                        .and_then(|n| n.get("shadowRoots"))
                        .and_then(|r| r.as_array())
                    {
                        hosts.extend(roots.iter().filter_map(|r| r.get("nodeId")?.as_i64()));
                    }
                }
                next = hosts;
            }
            scope = next;
            if scope.is_empty() {
                break;
            }
        }
        Ok(scope)
    }
}

/// Runs a DOM operation inside a transient `DOM.enable` -> `f` -> `DOM.disable`
/// scope, guaranteeing `DOM.disable` runs even on error or cancellation.
pub async fn with_dom<T, F, Fut>(profile_id: &str, f: F) -> Result<T>
where
    F: FnOnce(DomScope) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let s = get(profile_id).ok_or_else(|| anyhow!("not attached"))?;
    s.with_dom(f).await
}

/// Runs a selector that may cross shadow boundaries, one hop at a time:
/// `host > path >>> inner > path`. Each hop is an ordinary querySelectorAll
/// under the previous hop's node, which is the only way across — CSS itself
/// cannot express it.
pub async fn query_piercing(profile_id: &str, selector: &str) -> Result<Vec<i64>> {
    validate_selector(selector)?;
    let sel = selector.to_string();
    with_dom(profile_id, move |dom| async move { dom.query_piercing(&sel).await }).await
}

/// Identifies the element under a viewport point WITHOUT running any script in
/// the page: the DOM domain answers all of this, and nothing here ever enters
/// a JavaScript execution context. `DOM.resolveNode` would — it mints a
/// Runtime.RemoteObject — so it is deliberately not used.
///
/// Scoped inside [`with_dom`] so `InspectorDOMAgent` is disabled immediately
/// after the lookup finishes (or errors).
pub async fn pick_element(profile_id: &str, x: f64, y: f64) -> Result<Picked> {
    if !x.is_finite() || !y.is_finite() {
        return Err(anyhow!("pick coordinates must be finite"));
    }
    with_dom(profile_id, move |dom| async move {
        pick_element_in(&dom, x, y).await
    })
    .await
}

async fn pick_element_in(dom: &DomScope, x: f64, y: f64) -> Result<Picked> {
    // Deep, because the structural fallback needs the tree and the hit-test
    // only reports a nodeId once the document has been requested.
    let root = dom
        .call(
            "DOM.getDocument",
            json!({ "depth": -1, "pierce": true }),
        )
        .await?;
    let root_node = root.get("root").cloned().unwrap_or(Value::Null);
    let root_id = root_node
        .get("nodeId")
        .and_then(|v| v.as_i64())
        .context("no document root")?;

    // The caller works in VIEWPORT coordinates, which is what Motion wants.
    // getNodeForLocation does not: its parameter is a DOCUMENT point, and the
    // DOM agent subtracts the layout viewport's scroll offset from it before
    // hit-testing (inspector_dom_agent.cc names the local `document_point` and
    // passes it through LocalFrameView::DocumentToFrame). Handing it a
    // viewport point therefore probes `y - scrollY`: correct only at the very
    // top of a page, and above the viewport entirely once the operator has
    // scrolled a screenful — which is when they actually click anything.
    let metrics = dom.call("Page.getLayoutMetrics", json!({})).await?;
    let scroll = metrics
        .get("cssLayoutViewport")
        .cloned()
        .unwrap_or(Value::Null);
    let scroll_x = scroll.get("pageX").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let scroll_y = scroll.get("pageY").and_then(|v| v.as_f64()).unwrap_or(0.0);

    let hit = dom
        .call(
            "DOM.getNodeForLocation",
            json!({
                "x": (x + scroll_x) as i64,
                "y": (y + scroll_y) as i64,
                "includeUserAgentShadowDOM": false,
            }),
        )
        .await?;
    let backend_id = hit
        .get("backendNodeId")
        .and_then(|v| v.as_i64())
        .context("nothing under that point")?;

    let described = dom
        .call(
            "DOM.describeNode",
            json!({ "backendNodeId": backend_id, "depth": 1 }),
        )
        .await?;
    let node = described.get("node").cloned().unwrap_or(Value::Null);
    let node_id = hit.get("nodeId").and_then(|v| v.as_i64());

    let tag = node
        .get("localName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let empty: Vec<Value> = Vec::new();
    let attrs = node
        .get("attributes")
        .and_then(|a| a.as_array())
        .unwrap_or(&empty);

    // Ordered by how well each survives, and LANGUAGE-INDEPENDENT ones come
    // first — that ordering is the whole point.
    //
    // A label reads well in a recording ("Режим ИИ") and is the worst possible
    // thing to match on: the same button is "AI Mode" the moment the page is
    // served in another language, or when the site rewords it. Anything that
    // carries visible text is therefore a last resort, tried only after the
    // structural path, which cannot be translated at all.
    // An attribute selector still cannot cross a shadow boundary, so anything
    // built from this node's own attributes has to be anchored inside the tree
    // the node actually lives in. Without this every candidate for an element
    // in the browser's own pages came back with nought matches.
    let prefix = node_id
        .map(|id| shadow_prefix(&root_node, id))
        .unwrap_or_default();

    let mut candidates: Vec<String> = Vec::new();
    if let Some(v) = attr(attrs, "id") {
        candidates.push(format!("{prefix}#{v}"));
    }
    for name in ["data-testid", "data-test", "data-qa", "data-id", "name", "jsname"] {
        if let Some(v) = attr(attrs, name) {
            candidates.push(format!("{prefix}[{name}=\"{}\"]", css_escape(v)));
        }
    }
    if let Some(v) = attr(attrs, "type") {
        if tag == "input" || tag == "button" {
            candidates.push(format!("{prefix}{tag}[type=\"{}\"]", css_escape(v)));
        }
    }

    // A structural path, for the many real elements that carry no id, no name
    // and no label — most buttons on most sites. Walks up the tree adding
    // `tag:nth-of-type(k)` until the path is unique. Less durable than an id,
    // but far better than a screen position, which stops being right the
    // moment the window is a different size.
    if let Some(id) = node_id {
        candidates.extend(path_within(&root_node, id));
    }

    // Only now the ones that carry words. Better than a screen position, worse
    // than everything above, and useless the day the page changes language.
    for name in ["aria-label", "placeholder", "title", "alt"] {
        if let Some(v) = attr(attrs, name) {
            candidates.push(format!("{prefix}{tag}[{name}=\"{}\"]", css_escape(v)));
        }
    }

    // Keep the first candidate that matches exactly one node, and that node
    // ours. A selector that matches three buttons would click the wrong one on
    // the next run, which is worse than falling back to the point.
    let mut selector = String::new();
    let mut tried: Vec<String> = Vec::new();
    if node_id.is_none() {
        tried.push(
            "the page gave no node id — DOM.getDocument did not register the document".into(),
        );
    }
    for cand in candidates {
        let ids = match dom.query_piercing_in(root_id, &cand).await {
            Ok(v) => v,
            Err(e) => {
                tried.push(format!("{cand} — rejected by the page ({e})"));
                continue;
            }
        };
        if ids.len() != 1 {
            tried.push(format!("{cand} — {} matches", ids.len()));
            continue;
        }
        if let Some(mine) = node_id {
            // With the document requested we can confirm it is the same node.
            if ids[0] != mine {
                tried.push(format!("{cand} — unique, but a different node"));
                continue;
            }
        }
        selector = cand;
        break;
    }

    // A label for the step, from whatever the element carries. The child text
    // node comes back with depth:1, so no script is needed for it either.
    let text = node
        .get("children")
        .and_then(|c| c.as_array())
        .and_then(|c| {
            c.iter()
                .find(|n| n.get("nodeType").and_then(|t| t.as_i64()) == Some(3))
        })
        .and_then(|n| n.get("nodeValue"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(40).collect::<String>());

    let label = text
        .or_else(|| attr(attrs, "aria-label").map(str::to_string))
        .or_else(|| attr(attrs, "placeholder").map(str::to_string))
        .or_else(|| attr(attrs, "name").map(str::to_string))
        .unwrap_or_default();

    Ok(Picked { selector, tag, label, x, y, tried })
}

/// Waits for one occurrence of a CDP event, or gives up.
///
/// Subscribes BEFORE the caller does whatever triggers it — a subscription
/// taken afterwards misses events that arrive in between, which for a fast
/// navigation is most of them.
pub struct EventWait {
    rx: broadcast::Receiver<String>,
    /// The tab's session at the time; another tab's events do not count.
    page: Option<String>,
    /// Snapshot of the session so top-frame filtering stays accurate.
    session: Arc<Session>,
}

pub fn watch(profile_id: &str) -> Option<EventWait> {
    let s = get(profile_id)?;
    Some(EventWait { rx: s.events.subscribe(), page: s.page(), session: s })
}

impl EventWait {
    fn is_other_tab(&self, v: &Value) -> bool {
        let from = v.get("sessionId").and_then(|x| x.as_str());
        matches!((from, self.page.as_deref()), (Some(a), Some(b)) if a != b)
    }

    fn is_top_frame(&self, frame_id: Option<&str>) -> bool {
        let top = self
            .session
            .page_load
            .lock()
            .ok()
            .and_then(|pl| pl.top_frame_id.clone());
        match (top.as_deref(), frame_id) {
            (Some(t), Some(id)) => t == id,
            _ => true,
        }
    }

    pub async fn until(mut self, method: &str, timeout: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            match tokio::time::timeout(left, self.rx.recv()).await {
                Ok(Ok(raw)) => {
                    let v = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
                    let m = v.get("method").and_then(|x| x.as_str());
                    if m == Some(method) && !self.is_other_tab(&v) {
                        return true;
                    }
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    eprintln!("[cdp] EventWait::until lagged by {skipped} events");
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return false,
            }
        }
    }

    /// Waits for a top-frame load completion signal from the `Page` domain:
    /// `Page.loadEventFired`, top-frame `Page.frameStoppedLoading`, or
    /// top-frame `Page.lifecycleEvent` (`load` / `networkAlmostIdle` / `networkIdle`).
    pub async fn until_load(mut self, timeout: std::time::Duration) -> bool {
        let entry_seq = self.session.page_load.lock().map(|pl| pl.seq).unwrap_or(0);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            match tokio::time::timeout(left, self.rx.recv()).await {
                Ok(Ok(raw)) => {
                    let v = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
                    if self.is_other_tab(&v) {
                        continue;
                    }
                    if self.is_load_event(&v) {
                        return true;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    eprintln!("[cdp] EventWait::until_load lagged by {skipped} events");
                    if let Ok(pl) = self.session.page_load.lock() {
                        if pl.seq != entry_seq && pl.load_fired && !pl.loading {
                            return true;
                        }
                    }
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return false,
            }
        }
    }

    /// Waits up to `timeout` for the next top-frame `Page` lifecycle/load/nav event.
    /// Keeps the subscription open so callers can wait across multiple transitions.
    pub async fn next_page_event(&mut self, timeout: std::time::Duration) -> Option<&'static str> {
        let entry_seq = self.session.page_load.lock().map(|pl| pl.seq).unwrap_or(0);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            match tokio::time::timeout(left, self.rx.recv()).await {
                Ok(Ok(raw)) => {
                    let v = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
                    if self.is_other_tab(&v) {
                        continue;
                    }
                    if self.is_load_event(&v) {
                        return Some("load");
                    }
                    let m = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
                    let params = v.get("params").unwrap_or(&Value::Null);
                    match m {
                        "Page.domContentEventFired" => return Some("domcontentloaded"),
                        "Page.lifecycleEvent" => {
                            let fid = params.get("frameId").and_then(|x| x.as_str());
                            if !self.is_top_frame(fid) {
                                continue;
                            }
                            match params.get("name").and_then(|x| x.as_str()) {
                                Some("DOMContentLoaded") => return Some("domcontentloaded"),
                                Some("init") => return Some("loading"),
                                _ => {}
                            }
                        }
                        "Page.frameStartedLoading" => {
                            let fid = params.get("frameId").and_then(|x| x.as_str());
                            if self.is_top_frame(fid) {
                                return Some("loading");
                            }
                        }
                        "Page.frameNavigated" => {
                            if params.pointer("/frame/parentId").is_none() {
                                return Some("navigated");
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    eprintln!("[cdp] EventWait::next_page_event lagged by {skipped} events");
                    if let Ok(pl) = self.session.page_load.lock() {
                        if pl.seq != entry_seq {
                            if pl.load_fired && !pl.loading {
                                return Some("load");
                            }
                            if pl.dom_content_loaded {
                                return Some("domcontentloaded");
                            }
                            if pl.loading {
                                return Some("loading");
                            }
                        }
                    }
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return None,
            }
        }
    }

    fn is_load_event(&self, v: &Value) -> bool {
        let m = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
        let params = v.get("params").unwrap_or(&Value::Null);
        match m {
            "Page.loadEventFired" => true,
            "Page.frameStoppedLoading" => {
                let fid = params.get("frameId").and_then(|x| x.as_str());
                self.is_top_frame(fid)
            }
            "Page.lifecycleEvent" => {
                let fid = params.get("frameId").and_then(|x| x.as_str());
                let name = params.get("name").and_then(|x| x.as_str()).unwrap_or("");
                self.is_top_frame(fid)
                    && matches!(name, "load" | "networkAlmostIdle" | "networkIdle")
            }
            _ => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn info(id: &str, url: &str, title: &str) -> Value {
        json!({ "targetId": id, "type": "page", "url": url, "title": title })
    }

    fn three() -> Tabs {
        let mut t = Tabs::default();
        t.upsert(&info("a", "https://site.example/login", "Sign in"), true);
        t.touch("a");
        t.upsert(&info("b", "https://mail.example/inbox", "Inbox (3)"), false);
        t.upsert(&info("c", "about:blank", ""), false);
        t
    }

    #[test]
    fn only_tabs_are_tabs() {
        assert!(is_tab(&info("a", "https://x.example/", "")));
        assert!(!is_tab(&json!({ "targetId": "w", "type": "service_worker", "url": "https://x/" })));
        assert!(!is_tab(&json!({ "targetId": "d", "type": "page", "url": "devtools://devtools/bundled/inspector.html" })));
        assert!(!is_tab(&json!({ "targetId": "s", "type": "page", "url": "chrome://tab-search.top-chrome/" })));
        assert!(!is_tab(&json!({ "targetId": "p", "type": "page", "subtype": "prerender", "url": "https://x/" })));
    }

    #[test]
    fn tabs_keep_their_opening_order_and_refresh_in_place() {
        let mut t = three();
        assert!(!t.upsert(&info("b", "https://mail.example/msg/1", "Your code"), false));
        let v = t.view(Some("a"));
        assert_eq!(v.iter().map(|x| x.index).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(v[1].title, "Your code");
        assert!(v[0].active && !v[1].active);
        assert!(v[0].seq < v[1].seq && v[1].seq < v[2].seq);
    }

    #[test]
    fn a_closed_tab_hands_back_to_the_one_current_before_it() {
        let mut t = three();
        t.touch("b");
        t.touch("c");
        assert_eq!(t.fallback("c").as_deref(), Some("b"));
        t.remove("b");
        assert_eq!(t.fallback("c").as_deref(), Some("a"));
        // A late report of a closed tab does not reopen it.
        assert!(!t.upsert(&info("b", "https://mail.example/inbox", "Inbox"), false));
        assert!(t.open.iter().all(|x| x.id != "b"));
        // Never current, but open: the newest other tab.
        let mut u = Tabs::default();
        u.upsert(&info("x", "https://x/", ""), true);
        u.upsert(&info("y", "https://y/", ""), false);
        assert_eq!(u.fallback("z").as_deref(), Some("y"));
        assert_eq!(u.fallback("y").as_deref(), Some("x"));
        let mut one = Tabs::default();
        one.upsert(&info("x", "https://x/", ""), true);
        assert_eq!(one.fallback("x"), None);
    }

    #[test]
    fn a_step_names_a_tab_by_number_address_or_title() {
        let v = three().view(Some("a"));
        let by = |index: Option<usize>, url: &str, title: &str| {
            find_tab(&v, &TabQuery { index, url: url.into(), title: title.into() }).map(|t| t.id)
        };
        assert_eq!(by(Some(2), "", "").as_deref(), Some("b"));
        assert_eq!(by(None, "MAIL.example", "").as_deref(), Some("b"));
        assert_eq!(by(None, "", "inbox").as_deref(), Some("b"));
        assert_eq!(by(None, "example", "").as_deref(), Some("a"), "the first in opening order");
        assert_eq!(by(Some(1), "mail", ""), None, "every part given has to hold");
        assert_eq!(by(Some(9), "", ""), None);
        assert!(TabQuery::default().is_empty());
        assert!(!TabQuery { title: "x".into(), ..Default::default() }.is_empty());
    }

    #[test]
    fn a_new_tab_is_one_nothing_has_been_to() {
        let mut t = three();
        let v = t.view(Some("a"));
        assert_eq!(newest_unseen(&v, "").map(|x| x.id).as_deref(), Some("c"));
        assert_eq!(newest_unseen(&v, "mail").map(|x| x.id).as_deref(), Some("b"));
        // Been there: no longer new, so a later wait does not take it again.
        t.touch("c");
        t.touch("b");
        t.touch("a");
        assert_eq!(newest_unseen(&t.view(Some("a")), ""), None);
    }

    #[test]
    fn a_tab_opened_after_a_click_is_told_from_older_ones() {
        let mut t = three();
        let before = t.last_seq;
        assert_eq!(opened_after(&t.view(Some("a")), before), None);
        t.upsert(&info("d", "https://oauth.example/", "Authorize"), false);
        assert_eq!(opened_after(&t.view(Some("a")), before).map(|x| x.id).as_deref(), Some("d"));
        // A known tab that only changed its address is not a new one.
        t.upsert(&info("b", "https://mail.example/2", ""), false);
        assert_eq!(opened_after(&t.view(Some("a")), t.last_seq), None);
    }

    fn mock_session<F>(
        responder: F,
    ) -> (Arc<Session>, Arc<Mutex<Vec<String>>>)
    where
        F: Fn(&str, &Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel::<String>(64);
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));

        let session = Arc::new(Session {
            out: out_tx,
            pending: pending.clone(),
            next_id: AtomicU64::new(1),
            page_session: Mutex::new(Some("sid-1".into())),
            page_target: Mutex::new(Some("target-1".into())),
            pointer_pos: Mutex::new(None),
            pointer_lock: tokio::sync::Mutex::new(()),
            page_load: Mutex::new(PageLoadState::default()),
            tabs: Mutex::new(Tabs::default()),
            screencast: Mutex::new(None),
            switching: tokio::sync::Mutex::new(()),
            dom_lock: tokio::sync::Mutex::new(()),
            notify: Arc::new(|_, _| {}),
            events,
            by_run: AtomicBool::new(false),
        });

        let calls_bg = calls.clone();
        tokio::spawn(async move {
            while let Some(Message::Text(text)) = out_rx.recv().await {
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
                let params = v.get("params").cloned().unwrap_or(Value::Null);
                calls_bg.lock().unwrap().push(method.clone());
                let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
                if id != 0 {
                    let reply = responder(&method, &params);
                    if let Some(tx) = pending.lock().unwrap().remove(&id) {
                        let _ = tx.send(reply);
                    }
                }
            }
        });

        (session, calls)
    }

    pub(crate) fn install_mock_session<F>(
        profile_id: &str,
        responder: F,
    ) -> Arc<Mutex<Vec<String>>>
    where
        F: Fn(&str, &Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        let (session, calls) = mock_session(responder);
        sessions()
            .lock()
            .unwrap()
            .insert(profile_id.to_string(), session);
        calls
    }

    pub(crate) fn remove_mock_session(profile_id: &str) {
        sessions().lock().unwrap().remove(profile_id);
    }

    pub(crate) fn push_mock_page_event(profile_id: &str, method: &str, params: Value) {
        let Some(session) = get(profile_id) else { return };
        if let Ok(mut pl) = session.page_load.lock() {
            pl.apply_event(method, &params);
        }
        let msg = json!({
            "method": method,
            "params": params,
            "sessionId": "sid-1",
        });
        let _ = session.events.send(msg.to_string());
    }

    #[tokio::test]
    async fn bind_does_not_enable_dom_persistently() {
        let (session, calls) = mock_session(|method, _| match method {
            "Target.attachToTarget" => Ok(json!({ "sessionId": "sid-new" })),
            "Page.getFrameTree" => Ok(json!({
                "frameTree": { "frame": { "id": "F1", "loaderId": "L1", "url": "https://example.com/" } }
            })),
            _ => Ok(json!({})),
        });
        *session.page_session.lock().unwrap() = None;
        *session.page_target.lock().unwrap() = None;

        session.bind("target-1").await.expect("bind succeeds");
        let sent = calls.lock().unwrap().clone();
        assert!(sent.iter().any(|m| m == "Page.enable"), "Page.enable expected: {sent:?}");
        assert!(
            sent.iter().any(|m| m == "Page.setLifecycleEventsEnabled"),
            "Page.setLifecycleEventsEnabled expected: {sent:?}"
        );
        assert!(
            !sent.iter().any(|m| m == "DOM.enable"),
            "bind must NEVER leave DOM.enable active: {sent:?}"
        );
        let pl = session.page_load.lock().unwrap().clone();
        assert_eq!(pl.top_frame_id.as_deref(), Some("F1"));
        assert_eq!(pl.loader_id.as_deref(), Some("L1"));
        assert_eq!(pl.url, "https://example.com/");
    }

    #[tokio::test]
    async fn with_dom_scopes_enable_and_always_disables_on_success_and_error() {
        let (session, calls) = mock_session(|method, _| match method {
            "DOM.enable" | "DOM.disable" => Ok(json!({})),
            "DOM.getDocument" => Ok(json!({ "root": { "nodeId": 1 } })),
            "DOM.querySelectorAll" => Ok(json!({ "nodeIds": [42] })),
            _ => Err(format!("unexpected {method}")),
        });

        // Success path
        let ids = session
            .with_dom(|dom| async move { dom.query_piercing("#btn").await })
            .await
            .expect("query succeeds");
        assert_eq!(ids, vec![42]);
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["DOM.enable", "DOM.getDocument", "DOM.querySelectorAll", "DOM.disable"]
        );

        // Error path: DOM.disable still runs unconditionally
        calls.lock().unwrap().clear();
        let err = session
            .with_dom(|dom| async move {
                let _ = dom.call("DOM.getDocument", json!({ "depth": 0 })).await?;
                Err::<(), _>(anyhow!("simulated failure"))
            })
            .await;
        assert!(err.is_err());
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["DOM.enable", "DOM.getDocument", "DOM.disable"]
        );

        // Cancellation path: dropping a pending with_dom future sends DOM.disable via Drop.
        calls.lock().unwrap().clear();
        let fut = session.with_dom(|_dom| async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok::<(), anyhow::Error>(())
        });
        let _ = tokio::time::timeout(std::time::Duration::from_millis(25), fut).await;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(*calls.lock().unwrap(), vec!["DOM.enable", "DOM.disable"]);
    }

    #[tokio::test]
    async fn pick_element_always_disables_dom_even_when_hit_test_fails() {
        let (session, calls) = mock_session(|method, _| match method {
            "DOM.enable" | "DOM.disable" => Ok(json!({})),
            "DOM.getDocument" => Ok(json!({
                "root": { "nodeId": 1, "children": [] }
            })),
            "Page.getLayoutMetrics" => Ok(json!({
                "cssLayoutViewport": { "pageX": 0.0, "pageY": 0.0 }
            })),
            "DOM.getNodeForLocation" => Err("no node at point".into()),
            _ => Ok(json!({})),
        });

        let pid = format!("pick-test-{}", uuid::Uuid::new_v4().simple());
        sessions().lock().unwrap().insert(pid.clone(), session);
        let res = pick_element(&pid, 10.0, 20.0).await;
        sessions().lock().unwrap().remove(&pid);

        assert!(res.is_err());
        let sent = calls.lock().unwrap().clone();
        assert_eq!(sent.first().map(String::as_str), Some("DOM.enable"));
        assert_eq!(sent.last().map(String::as_str), Some("DOM.disable"));
    }

    #[test]
    fn page_load_state_tracks_top_frame_lifecycle_and_ignores_subframes() {
        let mut st = PageLoadState::default();
        st.apply_event(
            "Page.frameNavigated",
            &json!({ "frame": { "id": "top", "loaderId": "L1", "url": "https://a.example/" } }),
        );
        assert!(st.loading && !st.dom_content_loaded && !st.load_fired);

        // Subframe events do not prematurely mark top frame complete.
        st.apply_event("Page.frameStoppedLoading", &json!({ "frameId": "subframe" }));
        st.apply_event(
            "Page.lifecycleEvent",
            &json!({ "frameId": "subframe", "loaderId": "Lsub", "name": "load" }),
        );
        assert!(st.loading && !st.load_fired);

        st.apply_event("Page.domContentEventFired", &json!({ "timestamp": 1.0 }));
        assert!(st.dom_content_loaded && !st.load_fired);

        st.apply_event(
            "Page.lifecycleEvent",
            &json!({ "frameId": "top", "loaderId": "L1", "name": "load" }),
        );
        assert!(!st.loading && st.load_fired && st.dom_content_loaded);

        // New navigation resets load_fired.
        st.apply_event(
            "Page.frameNavigated",
            &json!({ "frame": { "id": "top", "loaderId": "L2", "url": "https://b.example/" } }),
        );
        assert!(st.loading && !st.load_fired && st.url == "https://b.example/");

        st.apply_event("Page.loadEventFired", &json!({ "timestamp": 2.0 }));
        assert!(!st.loading && st.load_fired);
    }

    #[test]
    fn pick_off_target_stays_within_viewport_and_keeps_minimum_distance() {
        // Standard 1280x800 viewport, target near top-left (153.6, 96.0) -> switches to opposite quadrant.
        let (ox, oy) = pick_off_target(150.0, 95.0, 1280.0, 800.0);
        assert!(ox >= 1.0 && ox <= 1279.0 && oy >= 1.0 && oy <= 799.0);
        assert!((150.0 - ox).hypot(95.0 - oy) >= 40.0);

        // Standard viewport, target at center -> top-left quadrant (12% of viewport).
        let (ox2, oy2) = pick_off_target(640.0, 400.0, 1280.0, 800.0);
        assert!((640.0 - ox2).hypot(400.0 - oy2) >= 40.0);

        // Tiny viewport where 40px cannot fit -> picks farthest clamped corner != target.
        let (ox3, oy3) = pick_off_target(10.0, 10.0, 30.0, 30.0);
        assert_eq!((ox3, oy3), (29.0, 29.0));
        assert_ne!((ox3, oy3), (10.0, 10.0));
    }

    #[tokio::test]
    async fn pointer_created_once_off_target_reused_across_moves_and_reset_on_bind_and_destroy() {
        let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let log_r = log.clone();
        let (session, _) = mock_session(move |method, params| {
            log_r.lock().unwrap().push((method.to_string(), params.clone()));
            match method {
                "Page.getLayoutMetrics" => Ok(json!({
                    "cssVisualViewport": { "clientWidth": 1280.0, "clientHeight": 800.0 }
                })),
                "Target.attachToTarget" => Ok(json!({ "sessionId": "sid-2" })),
                "Page.getFrameTree" => Ok(json!({
                    "frameTree": { "frame": { "id": "F2", "loaderId": "L2", "url": "https://b.example/" } }
                })),
                _ => Ok(json!({})),
            }
        });

        let pid = format!("ptr-test-{}", uuid::Uuid::new_v4().simple());
        sessions().lock().unwrap().insert(pid.clone(), session.clone());

        assert_eq!(pointer_pos(&pid), None);

        // First glide: creates pointer ONCE at off-target (ox, oy) >= 40px from (500, 300), then glides.
        glide_to(&pid, 500.0, 300.0, Some(64.0))
            .await
            .expect("first glide");
        assert_eq!(pointer_pos(&pid), Some((500.0, 300.0)));

        // Second glide and drag: reuse existing pointer, zero new Motion.createPointer calls.
        glide_to(&pid, 720.0, 420.0, None).await.expect("second glide");
        assert_eq!(pointer_pos(&pid), Some((720.0, 420.0)));
        drag_to(&pid, 820.0, 460.0, "left", Some(48.0))
            .await
            .expect("drag");
        assert_eq!(pointer_pos(&pid), Some((820.0, 460.0)));

        {
            let recorded = log.lock().unwrap().clone();
            let creates: Vec<&Value> = recorded
                .iter()
                .filter(|(m, _)| m == "Motion.createPointer")
                .map(|(_, p)| p)
                .collect();
            assert_eq!(creates.len(), 1, "expected exactly 1 createPointer: {recorded:?}");
            let ox = creates[0]["x"].as_f64().unwrap();
            let oy = creates[0]["y"].as_f64().unwrap();
            assert!((500.0 - ox).hypot(300.0 - oy) >= 40.0);
            assert!(ox >= 1.0 && ox <= 1279.0 && oy >= 1.0 && oy <= 799.0);
            assert_eq!(recorded.iter().filter(|(m, _)| m == "Motion.glideTo").count(), 2);
            assert_eq!(recorded.iter().filter(|(m, _)| m == "Motion.dragTo").count(), 1);
        }

        // Motion.destroyPointer resets pointer_pos so next ensure_pointer/glide_to creates a new pointer off-target.
        page_call(&pid, "Motion.destroyPointer", json!({}))
            .await
            .expect("destroyPointer");
        assert_eq!(pointer_pos(&pid), None);

        let (ox_e, oy_e) = ensure_pointer(&pid, 150.0, 95.0)
            .await
            .expect("ensure_pointer");
        assert!((150.0 - ox_e).hypot(95.0 - oy_e) >= 40.0);
        assert_eq!(pointer_pos(&pid), Some((ox_e, oy_e)));
        glide_to(&pid, 150.0, 95.0, None).await.expect("glide after destroy");
        assert_eq!(pointer_pos(&pid), Some((150.0, 95.0)));

        {
            let recorded = log.lock().unwrap().clone();
            let creates: Vec<&Value> = recorded
                .iter()
                .filter(|(m, _)| m == "Motion.createPointer")
                .map(|(_, p)| p)
                .collect();
            assert_eq!(creates.len(), 2, "expected new createPointer after destroyPointer");
            let ox2 = creates[1]["x"].as_f64().unwrap();
            let oy2 = creates[1]["y"].as_f64().unwrap();
            assert!((150.0 - ox2).hypot(95.0 - oy2) >= 40.0);
        }

        // Session::bind (tab switch) resets pointer_pos so the next tab creates its own pointer.
        session.bind("target-2").await.expect("bind resets pointer");
        assert_eq!(pointer_pos(&pid), None);

        glide_to(&pid, 300.0, 200.0, None).await.expect("glide on new tab");
        assert_eq!(pointer_pos(&pid), Some((300.0, 200.0)));
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|(m, _)| m == "Motion.createPointer")
                .count(),
            3
        );

        sessions().lock().unwrap().remove(&pid);
    }

    #[tokio::test]
    async fn empty_and_whitespace_selectors_rejected_before_dom_enable() {
        let calls = install_mock_session("empty-sel-guard", |method, _| {
            Err(format!("unexpected CDP call: {method}"))
        });

        for bad in ["", "   ", "\t\n", ">>>", "  >>>  "] {
            assert!(
                validate_selector(bad).is_err(),
                "validate_selector should reject {bad:?}"
            );
            let err = query_piercing("empty-sel-guard", bad)
                .await
                .expect_err("query_piercing must reject empty selector");
            assert!(err.to_string().contains("empty"), "{err}");
        }

        let err = pick_element("empty-sel-guard", f64::NAN, 10.0)
            .await
            .expect_err("pick_element must reject non-finite coords");
        assert!(err.to_string().contains("finite"), "{err}");

        assert!(
            calls.lock().unwrap().is_empty(),
            "no DOM.enable should be sent on invalid selectors/coords: {:?}",
            *calls.lock().unwrap()
        );
        remove_mock_session("empty-sel-guard");
    }

    #[tokio::test]
    async fn event_wait_recovers_from_broadcast_lag() {
        let (session, _) = mock_session(|_, _| Ok(json!({})));
        let pid = format!("lag-test-{}", uuid::Uuid::new_v4().simple());
        sessions().lock().unwrap().insert(pid.clone(), session.clone());

        // 1) EventWait::until skips over a Lagged gap and catches a subsequent target event.
        let waiter = watch(&pid).unwrap();
        for i in 0..100 {
            let _ = session
                .events
                .send(json!({ "method": "Network.requestWillBeSent", "params": { "i": i } }).to_string());
        }
        let _ = session
            .events
            .send(json!({ "method": "Page.domContentEventFired", "params": {} }).to_string());
        assert!(
            waiter
                .until("Page.domContentEventFired", std::time::Duration::from_millis(500))
                .await
        );

        // 2) EventWait::until_load observes PageLoadState transition even if load event was dropped in the gap.
        let waiter_load = watch(&pid).unwrap();
        let load_task = tokio::spawn(async move {
            waiter_load
                .until_load(std::time::Duration::from_millis(500))
                .await
        });
        tokio::task::yield_now().await;
        if let Ok(mut pl) = session.page_load.lock() {
            pl.apply_event("Page.loadEventFired", &json!({}));
        }
        for i in 0..100 {
            let _ = session
                .events
                .send(json!({ "method": "Network.dataReceived", "params": { "i": i } }).to_string());
        }
        assert!(load_task.await.unwrap());

        // 3) EventWait::next_page_event survives Lagged and reports state change.
        let mut waiter_next = watch(&pid).unwrap();
        let next_task = tokio::spawn(async move {
            waiter_next
                .next_page_event(std::time::Duration::from_millis(500))
                .await
        });
        tokio::task::yield_now().await;
        if let Ok(mut pl) = session.page_load.lock() {
            pl.apply_event("Page.frameStartedLoading", &json!({ "frameId": "F1" }));
            pl.apply_event("Page.loadEventFired", &json!({}));
        }
        for i in 0..100 {
            let _ = session
                .events
                .send(json!({ "method": "Network.dataReceived", "params": { "i": i } }).to_string());
        }
        assert_eq!(next_task.await.unwrap(), Some("load"));

        sessions().lock().unwrap().remove(&pid);
    }

    #[test]
    fn target_crashed_resets_page_load_and_pointer_pos() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (session, _) = mock_session(|_, _| Ok(json!({})));
            *session.pointer_pos.lock().unwrap() = Some((120.0, 240.0));
            {
                let mut pl = session.page_load.lock().unwrap();
                pl.apply_event(
                    "Page.frameNavigated",
                    &json!({ "frame": { "id": "F1", "loaderId": "L1", "url": "https://example.com/" } }),
                );
                pl.apply_event("Page.loadEventFired", &json!({}));
                assert!(pl.load_fired);
                assert_eq!(pl.url, "https://example.com/");
            }

            // Crash on an unrelated target leaves current state untouched.
            assert!(!session.handle_target_crashed(Some("other-target"), Some("other-sid")));
            assert_eq!(*session.pointer_pos.lock().unwrap(), Some((120.0, 240.0)));
            assert!(session.page_load.lock().unwrap().load_fired);

            // Crash on the active target resets both page_load and pointer_pos.
            assert!(session.handle_target_crashed(Some("target-1"), None));
            assert_eq!(*session.pointer_pos.lock().unwrap(), None);
            assert_eq!(*session.page_load.lock().unwrap(), PageLoadState::default());
        });
    }
}
