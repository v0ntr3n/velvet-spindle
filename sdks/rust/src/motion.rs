//! The engine's `Motion` domain — pointer movement, keystrokes, finger
//! gestures and turning the handset. Everything is produced inside the browser
//! process; nothing is injected into the page.
//!
//! The domain is deliberately absent from `/json/protocol` and
//! `Schema.getDomains`, so a page that enumerates the protocol cannot find
//! it. That also means chromiumoxide has no generated type for it, so the
//! calls go out through [`RawCommand`] below.
//!
//! It attaches to a PAGE. Everything it does happens to the page's widget,
//! and the handler reaches that widget through the target's own web contents
//! — a browser target has none, so every command sent to a browser session
//! answered "no live frame". It used to be built from the browser, and Motion
//! never worked from this SDK at all.
//!
//! Pointer and touch are exclusive: a profile claiming a touchscreen refuses
//! every pointer command, and one that does not refuses every finger command.
//!
//! ```no_run
//! # use shardx::{ShardX, motion::Motion};
//! # async fn demo(sdk: &ShardX, profile: shardx::Profile) -> anyhow::Result<()> {
//! let session = sdk.session(profile, Default::default()).await?;
//! let page = session.new_page("about:blank").await?;
//! let motion = Motion::new(&page);
//! motion.create_pointer(20.0, 20.0).await?;
//! motion.glide_to(640.0, 360.0, Some(220.0)).await?;
//! motion.tap("left", 1).await?;
//! motion.enter_text("hello there", false).await?;
//! # Ok(()) }
//! ```

use std::borrow::Cow;
use std::sync::Mutex as StdMutex;

use anyhow::Result;
use chromiumoxide::{Command, Method, Page};
use chromiumoxide_types::MethodId;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;

use crate::control::StealthCdp;

/// A CDP call to a domain chromiumoxide has no generated type for.
#[derive(Serialize)]
pub struct RawCommand {
    #[serde(skip)]
    method: &'static str,
    #[serde(flatten)]
    params: Value,
}

impl Method for RawCommand {
    fn identifier(&self) -> MethodId {
        Cow::Borrowed(self.method)
    }
}

impl Command for RawCommand {
    type Response = Value;
}

enum Transport<'a> {
    Page(&'a Page),
    Stealth(&'a StealthCdp),
}

/// Human input on one page. Cheap to make — it borrows the connection.
pub struct Motion<'a> {
    transport: Transport<'a>,
    pointer_pos: StdMutex<Option<(f64, f64)>>,
    pointer_lock: AsyncMutex<()>,
}

fn pick_off_target(off_target: Option<(f64, f64)>, vw: f64, vh: f64) -> (f64, f64) {
    let vw = if vw.is_finite() && vw > 0.0 { vw } else { 1280.0 };
    let vh = if vh.is_finite() && vh > 0.0 { vh } else { 800.0 };
    let max_x = (vw - 1.0).max(1.0);
    let max_y = (vh - 1.0).max(1.0);
    let clamp_pt = |px: f64, py: f64| -> (f64, f64) { (px.clamp(1.0, max_x), py.clamp(1.0, max_y)) };
    let (ox1, oy1) = clamp_pt(vw * 0.12, vh * 0.12);
    let Some((tx, ty)) = off_target else {
        return (ox1, oy1);
    };
    if !tx.is_finite() || !ty.is_finite() {
        return (ox1, oy1);
    }
    let dist_ok = |ox: f64, oy: f64| (tx - ox).hypot(ty - oy) >= 40.0;
    if dist_ok(ox1, oy1) {
        return (ox1, oy1);
    }
    let (ox2, oy2) = clamp_pt(vw * 0.85, vh * 0.85);
    if dist_ok(ox2, oy2) {
        return (ox2, oy2);
    }
    let corners = [(1.0, 1.0), (max_x, 1.0), (1.0, max_y), (max_x, max_y)];
    corners
        .into_iter()
        .max_by(|&(ax, ay), &(bx, by)| {
            let da = (tx - ax).hypot(ty - ay);
            let db = (tx - bx).hypot(ty - by);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or((ox1, oy1))
}

impl<'a> Motion<'a> {
    pub fn new(page: &'a Page) -> Self {
        Self {
            transport: Transport::Page(page),
            pointer_pos: StdMutex::new(None),
            pointer_lock: AsyncMutex::new(()),
        }
    }

    pub fn from_cdp(cdp: &'a StealthCdp) -> Self {
        Self {
            transport: Transport::Stealth(cdp),
            pointer_pos: StdMutex::new(None),
            pointer_lock: AsyncMutex::new(()),
        }
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        match self.transport {
            Transport::Page(page) => {
                let r = page.execute(RawCommand { method, params }).await?;
                Ok(r.result.clone())
            }
            Transport::Stealth(cdp) => cdp.send(method, params).await,
        }
    }

    async fn viewport_dimensions(&self) -> (f64, f64) {
        if let Ok(m) = self.call("Page.getLayoutMetrics", json!({})).await {
            let v = m
                .get("cssVisualViewport")
                .or_else(|| m.get("visualViewport"))
                .or_else(|| m.get("cssLayoutViewport"))
                .or_else(|| m.get("layoutViewport"));
            if let Some(v) = v {
                let w = v.get("clientWidth").and_then(Value::as_f64).unwrap_or(0.0);
                let h = v.get("clientHeight").and_then(Value::as_f64).unwrap_or(0.0);
                if w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0 {
                    return (w, h);
                }
            }
        }
        (1280.0, 800.0)
    }

    async fn ensure_pointer_locked(&self, off_target: Option<(f64, f64)>) -> Result<(f64, f64)> {
        if let Some(pos) = *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) {
            return Ok(pos);
        }
        let (vw, vh) = self.viewport_dimensions().await;
        let (ox, oy) = pick_off_target(off_target, vw, vh);
        self.call("Motion.createPointer", json!({ "x": ox, "y": oy })).await?;
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((ox, oy));
        Ok((ox, oy))
    }

    fn ms(v: &Value) -> f64 {
        v.get("durationMs").and_then(Value::as_f64).unwrap_or(0.0)
    }

    // ---- pointer ----

    /// Currently tracked pointer coordinates `(x, y)` on this `Motion` instance, if initialized.
    pub fn pointer_pos(&self) -> Option<(f64, f64)> {
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ensure the per-instance `Motion` pointer exists (one-time `Motion.createPointer`).
    /// When uninitialized, picks an off-target position inside the viewport (>= 40px from
    /// `off_target`, or near the viewport origin if `None`). Subsequent calls reuse the
    /// existing pointer without emitting another `Motion.createPointer`.
    pub async fn ensure_pointer(&self, off_target: Option<(f64, f64)>) -> Result<(f64, f64)> {
        let _guard = self.pointer_lock.lock().await;
        self.ensure_pointer_locked(off_target).await
    }

    /// Where the cursor starts. Not a movement — call it before anything else,
    /// since a guessed origin produces the wrong duration and curve.
    pub async fn create_pointer(&self, x: f64, y: f64) -> Result<()> {
        let _guard = self.pointer_lock.lock().await;
        self.call("Motion.createPointer", json!({ "x": x, "y": y })).await?;
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
        Ok(())
    }

    /// As above, but overriding the profile's pace and motor seed. Leave the
    /// seed unset in production: the per-profile signature is the point.
    pub async fn create_pointer_with(
        &self,
        x: f64,
        y: f64,
        pace_scale: Option<f64>,
        seed: Option<i64>,
    ) -> Result<()> {
        let _guard = self.pointer_lock.lock().await;
        let mut p = json!({ "x": x, "y": y });
        if let Some(v) = pace_scale {
            p["paceScale"] = json!(v);
        }
        if let Some(v) = seed {
            p["seed"] = json!(v);
        }
        self.call("Motion.createPointer", p).await?;
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
        Ok(())
    }

    /// Move along a human trajectory, creating the pointer once off-target if uninitialized.
    /// `target_width` is the element's real width; it feeds Fitts's law, so a small target genuinely takes longer.
    pub async fn glide_to(&self, x: f64, y: f64, target_width: Option<f64>) -> Result<f64> {
        let _guard = self.pointer_lock.lock().await;
        self.ensure_pointer_locked(Some((x, y))).await?;
        let mut p = json!({ "x": x, "y": y });
        if let Some(w) = target_width {
            p["targetWidth"] = json!(w);
        }
        let res = self.call("Motion.glideTo", p).await?;
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
        Ok(Self::ms(&res))
    }

    /// Press and release where the pointer already is.
    pub async fn tap(&self, button: &str, click_count: u8) -> Result<f64> {
        let p = json!({ "button": button, "clickCount": click_count });
        Ok(Self::ms(&self.call("Motion.tap", p).await?))
    }

    /// Press here, travel with the button held, release there (creates pointer once
    /// off-target if uninitialized).
    pub async fn drag_to(
        &self,
        x: f64,
        y: f64,
        target_width: Option<f64>,
        button: &str,
    ) -> Result<f64> {
        let _guard = self.pointer_lock.lock().await;
        self.ensure_pointer_locked(Some((x, y))).await?;
        let mut p = json!({ "x": x, "y": y, "button": button });
        if let Some(w) = target_width {
            p["targetWidth"] = json!(w);
        }
        let res = self.call("Motion.dragTo", p).await?;
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
        Ok(Self::ms(&res))
    }

    /// Scroll under the pointer with the device the profile's platform implies
    /// — a trackpad on macOS, a notched wheel elsewhere. Does not move the
    /// pointer: a scroll happens under whatever the cursor is already over.
    pub async fn wheel(&self, delta_y: f64, delta_x: Option<f64>) -> Result<f64> {
        let mut p = json!({ "deltaY": delta_y });
        if let Some(dx) = delta_x {
            p["deltaX"] = json!(dx);
        }
        Ok(Self::ms(&self.call("Motion.wheel", p).await?))
    }

    /// Type into whatever has focus, key by key. `allow_typos` lets the profile
    /// make and correct a mistake, which changes the value that lands.
    pub async fn enter_text(&self, text: &str, allow_typos: bool) -> Result<f64> {
        let p = json!({ "text": text, "allowTypos": allow_typos });
        Ok(Self::ms(&self.call("Motion.enterText", p).await?))
    }

    /// One named key ("Enter", "Tab", "ArrowDown") or a printable character,
    /// which resolves through the profile's own keyboard layout.
    pub async fn press_key(&self, key: &str, modifiers: &[&str]) -> Result<f64> {
        let mut p = json!({ "key": key });
        if !modifiers.is_empty() {
            p["modifiers"] = json!(modifiers);
        }
        Ok(Self::ms(&self.call("Motion.pressKey", p).await?))
    }

    pub async fn destroy_pointer(&self) -> Result<()> {
        let _guard = self.pointer_lock.lock().await;
        self.call("Motion.destroyPointer", json!({})).await?;
        *self.pointer_pos.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    // ---- touch (phone profiles only) ----
    //
    // A finger is not on the glass between commands, so unlike the pointer
    // there is nothing to create first: each call places its own contacts,
    // plays the whole gesture and lifts them.

    /// `target_width` defaults to 44 in the core — the smallest tappable
    /// target, which is the pessimistic assumption.
    pub async fn touch_tap(
        &self,
        x: f64,
        y: f64,
        target_width: Option<f64>,
        tap_count: u8,
    ) -> Result<f64> {
        let mut p = json!({ "x": x, "y": y, "tapCount": tap_count });
        if let Some(w) = target_width {
            p["targetWidth"] = json!(w);
        }
        Ok(Self::ms(&self.call("Motion.touchTap", p).await?))
    }

    /// The phone's context menu. `hold_ms` is floored above the browser's own
    /// long-press threshold — a shorter hold is a slow tap, and gives a click
    /// instead of a menu with nothing to say why.
    pub async fn touch_long_press(&self, x: f64, y: f64, hold_ms: Option<f64>) -> Result<f64> {
        let mut p = json!({ "x": x, "y": y });
        if let Some(v) = hold_ms {
            p["holdMs"] = json!(v);
        }
        Ok(Self::ms(&self.call("Motion.touchLongPress", p).await?))
    }

    /// `flick` lifts the finger while it is still moving, which is what flings
    /// the page. `None` lets the profile decide.
    pub async fn touch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        flick: Option<bool>,
    ) -> Result<f64> {
        let mut p = json!({ "fromX": from.0, "fromY": from.1, "toX": to.0, "toY": to.1 });
        if let Some(v) = flick {
            p["flick"] = json!(v);
        }
        Ok(Self::ms(&self.call("Motion.touchSwipe", p).await?))
    }

    /// Drag, not scroll: the contact stays still until the long-press timers
    /// have fired, which is when a page's drag-and-drop starts.
    pub async fn touch_drag(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        hold_ms: Option<f64>,
    ) -> Result<f64> {
        let mut p = json!({ "fromX": from.0, "fromY": from.1, "toX": to.0, "toY": to.1 });
        if let Some(v) = hold_ms {
            p["holdMs"] = json!(v);
        }
        Ok(Self::ms(&self.call("Motion.touchDrag", p).await?))
    }

    /// Above 1 spreads, below 1 pinches. Fails rather than delivering a gesture
    /// below the browser's recognition thresholds, which would look like
    /// success and zoom nothing.
    pub async fn pinch(&self, x: f64, y: f64, scale: f64, rotation: Option<f64>) -> Result<f64> {
        let mut p = json!({ "x": x, "y": y, "scale": scale });
        if let Some(v) = rotation {
            p["rotation"] = json!(v);
        }
        Ok(Self::ms(&self.call("Motion.pinch", p).await?))
    }

    // ---- the handset itself ----

    /// Turn the phone. Physical: the sensors move first and the picture commits
    /// at the end, so `screen.width` read after this returns is already the
    /// turned one. `angle` is 0, 90, 180 or 270 — anything else is refused.
    ///
    /// Returns the raw reply: `angle`, `type`, `screenWidth`, `screenHeight`,
    /// `durationMs`.
    pub async fn set_orientation(&self, angle: i32, turn_ms: Option<f64>) -> Result<Value> {
        let mut p = json!({ "angle": angle });
        if let Some(v) = turn_ms {
            p["turnMs"] = json!(v);
        }
        self.call("Motion.setOrientation", p).await
    }
}

#[cfg(test)]
mod tests {
    use super::Motion;
    use crate::control::StealthCdp;
    use async_tungstenite::tokio::accept_async;
    use async_tungstenite::tungstenite::Message;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};

    #[tokio::test]
    async fn motion_from_cdp_drives_stealth_cdp() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("ws://127.0.0.1:{port}/devtools/browser/motion");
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
                    "Target.getTargets" => json!({
                        "id": id,
                        "result": { "targetInfos": [{ "targetId": "T1", "type": "page" }] }
                    }),
                    "Target.attachToTarget" => json!({
                        "id": id,
                        "result": { "sessionId": "S1" }
                    }),
                    m if m.starts_with("Motion.") => json!({
                        "id": id,
                        "result": { "durationMs": 42.0 }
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

        let cdp = StealthCdp::connect(&url).await.unwrap();
        let motion = Motion::from_cdp(&cdp);
        motion.create_pointer(15.0, 25.0).await.unwrap();
        assert_eq!(motion.glide_to(320.0, 240.0, Some(120.0)).await.unwrap(), 42.0);
        assert_eq!(motion.tap("left", 1).await.unwrap(), 42.0);
        assert_eq!(motion.enter_text("hello", false).await.unwrap(), 42.0);
        assert_eq!(motion.wheel(120.0, None).await.unwrap(), 42.0);
        cdp.close().await.unwrap();

        let seen = srv.await.unwrap();
        assert_eq!(
            seen,
            vec![
                ("Target.getTargets".to_string(), None),
                ("Target.attachToTarget".to_string(), None),
                ("Page.enable".to_string(), Some("S1".to_string())),
                ("Motion.createPointer".to_string(), Some("S1".to_string())),
                ("Motion.glideTo".to_string(), Some("S1".to_string())),
                ("Motion.tap".to_string(), Some("S1".to_string())),
                ("Motion.enterText".to_string(), Some("S1".to_string())),
                ("Motion.wheel".to_string(), Some("S1".to_string())),
                ("Browser.close".to_string(), None),
            ]
        );
    }

    #[tokio::test]
    async fn motion_ensure_pointer_creates_once_off_target_and_tracks_pointer_pos() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("ws://127.0.0.1:{port}/devtools/page/motion-ensure");
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let mut recorded = Vec::new();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(txt) = msg else { continue };
                let req: Value = serde_json::from_str(&txt).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                let params = req["params"].clone();
                recorded.push((method.clone(), params));
                let resp = match method.as_str() {
                    "Page.getLayoutMetrics" => json!({
                        "id": id,
                        "result": { "cssVisualViewport": { "clientWidth": 1000.0, "clientHeight": 800.0 } }
                    }),
                    m if m.starts_with("Motion.") => json!({ "id": id, "result": { "durationMs": 25.0 } }),
                    "Browser.close" => {
                        let _ = ws.send(Message::Text(json!({ "id": id, "result": {} }).to_string())).await;
                        break;
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                let _ = ws.send(Message::Text(resp.to_string())).await;
            }
            recorded
        });

        let cdp = StealthCdp::connect(&url).await.unwrap();
        let motion = Motion::from_cdp(&cdp);
        assert_eq!(motion.pointer_pos(), None);

        // Concurrent glide_to near (120, 96) emits a single off-target Motion.createPointer at (850, 680).
        let (d1, d2) = tokio::join!(
            motion.glide_to(120.0, 96.0, Some(80.0)),
            motion.glide_to(500.0, 300.0, Some(100.0)),
        );
        assert_eq!(d1.unwrap(), 25.0);
        assert_eq!(d2.unwrap(), 25.0);
        assert!(motion.pointer_pos().is_some());

        assert_eq!(motion.drag_to(620.0, 340.0, None, "left").await.unwrap(), 25.0);
        assert_eq!(motion.pointer_pos(), Some((620.0, 340.0)));
        assert_eq!(motion.ensure_pointer(Some((10.0, 10.0))).await.unwrap(), (620.0, 340.0));

        motion.destroy_pointer().await.unwrap();
        assert_eq!(motion.pointer_pos(), None);

        // After destroy_pointer, ensure_pointer(None) initializes at viewport origin offset (120, 96).
        assert_eq!(motion.ensure_pointer(None).await.unwrap(), (120.0, 96.0));
        assert_eq!(motion.pointer_pos(), Some((120.0, 96.0)));
        cdp.close().await.unwrap();

        let recorded = srv.await.unwrap();
        let creates: Vec<_> = recorded
            .iter()
            .filter(|(m, _)| m == "Motion.createPointer")
            .collect();
        assert_eq!(creates.len(), 2, "expected 1 create before destroy and 1 after: {recorded:?}");
        assert_eq!(creates[0].1, json!({ "x": 850.0, "y": 680.0 }));
        assert_eq!(creates[1].1, json!({ "x": 120.0, "y": 96.0 }));
    }
}
