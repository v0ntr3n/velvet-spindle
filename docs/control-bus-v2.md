# ShardX Control Bus Protocol v2 (`--shardx-bus`)

## 1. Overview & Zero-CDP Architecture

The ShardX Control Bus (`src-tauri/src/sync_bus.rs`) is a loopback NDJSON-over-TCP broker launched by the ShardBrowser Launcher and connected to by each ShardX browser process via `--shardx-bus=127.0.0.1:<port>`, `--shardx-bus-token=<token>`, `--shardx-sync-profile=<profile_id>`, and (when participating in a sync group) `--shardx-sync-group=<group>`.

### Why Zero-CDP?

Standard browser automation protocols (CDP over `--remote-debugging-port`) expose detectable runtime side channels and instrumentation artifacts:

- **`Runtime.enable` / `Performance.enable`**: Causes V8 inspector stack/argument serialization probes (`Error().stack` getter traps, `console.debug` serialization hooks) to leak automation presence (`cdp.rt`).
- **`DOM.enable` (`InspectorDOMAgent`)**: Attaching the DOM agent imposes a 2.5x–5x slowdown on dense DOM mutation/query loops (`domTiming`), creating a measurable timing oracle.
- **`Input.dispatchMouseEvent` / `Input.dispatchKeyEvent`**: Synthetic CDP events frequently exhibit zero-movement clicks (`mv.mz`), constant-cadence or missing coalesced events (`coN` / `dv.ci`), anomalous `pointerdown.pressure` (`pressure !== 0.5`), or missing `KeyboardEvent.code` (`nocode`).

Control Bus v2 decouples **state/DOM/navigation queries** from CDP by running them over the trusted `--shardx-bus` loopback channel while pairing them with **OS-level relative Win32 input** (`src-tauri/src/os_input/`) when running in Zero-CDP mode—eliminating `--remote-debugging-port=0` and `Runtime.enable`/`DOM.enable` completely while retaining 100% backward compatibility with v1 window-sync engines.

---

## 2. Transport & Security Model

- **Bind Address**: `127.0.0.1:0` (IPv4 loopback only, OS-assigned ephemeral port). Never binds to `0.0.0.0` or LAN interfaces.
- **Socket Options**: `TCP_NODELAY` (`set_nodelay(true)`) is enabled immediately on accept so interactive keystrokes and RPC frames are not delayed by Nagle buffering.
- **Framing**: Line-delimited JSON (NDJSON, UTF-8, `\n`-terminated). Empty lines and unparseable JSON lines are ignored.
- **Bounded Outbound Queue**: Each connected `Member` has a bounded outbound channel (`MEMBER_OUTBOUND_CAPACITY = 512` frames). If a slow or wedged consumer fills its queue, excess frames are dropped rather than blocking the broker or growing memory unboundedly.
- **Authentication**: Loopback binding alone does not authorize local processes. The Launcher generates a per-session secret `token` and passes it to spawned browser processes via `--shardx-bus-token`. The first line sent by any client **must** be a `Hello` object whose `token` matches `Bus::token`; connections with invalid JSON or mismatched tokens are immediately dropped without response.
- **Trust Boundary**: Only the Launcher sends v2 RPC requests and window control directives (`bounds`, `close`, `quit`, `fill`, `focus`, `suspended`). Browsers may only publish v1 `t` input actions (when in a sync group), `helper` page offers, `change_ip` requests, and v2 RPC replies matching in-flight requests issued to that specific `Member` connection.

---

## 3. Handshake & Capability Negotiation (`Hello`)

Immediately after connecting to `127.0.0.1:<port>`, the browser sends a single-line JSON `Hello` greeting:

### v1 Greeting (Legacy Engines)
```json
{"hello":"<group>","token":"<session-token>","profile":"<profile-id>","win":{"w":1280,"h":800,"max_w":1920,"max_h":1080,"fixed":false},"quit":true}
```

### v2 Greeting (RPC-Capable Engines)
```json
{"hello":"<group>","token":"<session-token>","profile":"<profile-id>","win":{"w":1280,"h":800,"max_w":1920,"max_h":1080,"fixed":false},"quit":true,"protocol_version":2,"capabilities":["rpc-v2"]}
```

### `Hello` Field Reference

| Field | Type | Default | Description |
|---|---|---|---|
| `hello` | `string` | required | Sync group name (typically `"default"` for standalone profiles or a user group name). |
| `token` | `string` | `""` | Per-session bus authentication token; must equal `Bus.token`. |
| `profile` | `string` | `""` | Profile ID running in this browser instance. |
| `win` | `WindowBox` | all-zero | `{w, h, max_w, max_h, fixed}` window bounds and claimed screen ceiling in DIP. |
| `quit` | `bool` | `false` | Whether the browser supports `{"quit":true}` (bypassing `beforeunload` prompts). |
| `protocol_version` | `u32 \| null` | `null` | Optional protocol version. `null` or `1` for v1 engines; `2` for v2 engines. |
| `capabilities` | `string[]` | `[]` | Optional capability tokens. `"rpc-v2"` advertises correlated v2 RPC support. |

### Capability Negotiation Rules

- A connected `Member` is considered RPC-v2 capable (`supports_rpc`) if **`protocol_version >= Some(2)`** OR **`capabilities` contains `"rpc-v2"`**.
- Older v1 engines omitting `protocol_version` and `capabilities` default to `None` and `[]`, continuing to operate identically with all v1 features.
- `Bus::supports_rpc(profile)` returns `true` if any currently connected `Member` for `profile` satisfies `supports_rpc`.

---

## 4. v1 Message Catalog (100% Backward Compatible)

### Browser → Launcher

| Message | Example | Behavior |
|---|---|---|
| **Mirrored Action (`t`)** | `{"t":"mouse","x":100,"y":200}` | Any JSON object containing `"t"` (and **not** a v2 RPC packet) is fanned out verbatim to all non-excluded peers in the same `group`, except the sender. Ignored when group is paused or sender is excluded. |
| **Page Helper Offer (`helper`)** | `{"helper":{"fields":[{"kind":"email"}]}}` | Stored per `profile` in `State.helper`; emits `helper-changed` Tauri event when the sorted field-kind key changes. Never fanned out. |
| **Rotate IP (`change_ip`)** | `{"change_ip":true}` | Triggers `launch::change_ip_from_browser(&profile)` and replies **only** to that window's socket (`own` channel). Never fanned out. |

### Launcher → Browser

| Directive | Example | Semantics |
|---|---|---|
| **Layout Bounds** | `{"bounds":{"x":0,"y":0,"w":640,"h":800},"activate":true}` | Sent by `Bus::arrange` (`row`, `grid`, `cascade`) and replayed on late join. |
| **Graceful Close** | `{"close":true}` | Sent by `Bus::stop` or `Bus::close`; browser closes cleanly and flushes cookies/session. |
| **Force Quit** | `{"quit":true}` | Sent by `Bus::quit` only to members with `quit: true` in `Hello`; bypasses `"Leave site?"` prompts. |
| **Auto-Fill** | `{"fill":true}` | Sent by `Bus::fill` or `Bus::fill_group` to non-excluded members to fill detected helper fields. |
| **Focus Window** | `{"focus":true}` | Sent by `Bus::focus` to raise/activate the profile's browser window. |
| **Suspend / Resume** | `{"suspended":true}` / `{"suspended":false}` | Sent by `Bus::set_paused`, `Bus::set_excluded`, or on join to a paused group. |

---

## 5. v2 Correlated RPC Framing

All v2 RPC calls are **point-to-point** between the Launcher and a single `Member` connection and are **never** broadcast to sync group peers.

### Outgoing Request (Launcher → Browser)

```json
{"id":"1","tab_id":"tab-42","method":"nav.goto","params":{"url":"http://127.0.0.1:8080/"}}
```

- `id` (`string | integer`, required): Launcher-generated correlation identifier. Note: `"v": 2` is optional on the wire and not required by either side.
- `tab_id` (`string`, optional): Target tab identifier; omitted (or `null`) for browser/active-tab scoped operations.
- `method` (`string`, required): Namespaced RPC method name (see §7).
- `params` (`object | value`, required): Method-specific parameters (`{}` when empty).

### Incoming Response (Browser → Launcher)

Success:
```json
{"id":"1","ok":true,"result":{"url":"http://127.0.0.1:8080/","status":200}}
```

Error:
```json
{"id":"1","ok":false,"error":{"code":"NO_SUCH_TAB","message":"tab-42 does not exist"}}
```

Optional `"v": 2` acceptance & ID normalization:
- Incoming replies **may** include `"v": 2` (accepted if present, never required).
- `id` may be either a JSON string (`"1"`) or JSON integer (`1`); `normalize_rpc_id` normalizes both to a canonical string key so replies match regardless of string/integer representation.
- `error.code` accepts either a string or numeric JSON code (normalized to `String`).

---

## 6. Isolation, Routing, and Failure Semantics

1. **Zero-Leak Fan-Out Isolation (`is_action`)**:
   - `is_action` / `is_action_value` returns `false` if:
     - `v == 2`, **or**
     - the object contains `"id"` alongside any of `"method"`, `"ok"`, `"result"`, or `"error"`.
   - Even if a malformed v2 RPC packet contains `"t"`, it is **never** passed to `fan_out`.
2. **Single-Parse Dispatch (`serve`)**:
   - Each incoming line is parsed once into `serde_json::Value` before dispatching through `change_ip` → `helper` → `parse_rpc_reply` → `is_action_value`.
3. **Target Member Selection (`Bus::rpc`)**:
   - Routes to the **newest** connected `Member` (`max_by_key(|m| m.id)`) matching `profile` and `supports_rpc()`.
4. **Per-Member Pending Correlation (`pending_rpc`)**:
   - Keyed by `(member_id, normalized_id)`.
   - Concurrent in-flight RPCs on the same connection may complete out-of-order and resolve strictly by `id`.
   - **Timeout**: Removing `(member_id, req_id)` on `tokio::time::timeout` prevents leaked `oneshot` entries.
   - **Disconnect (EOF)**: When `Member` `id` closes or crashes, only `(m_id, _)` entries where `m_id == id` are drained and failed immediately with error code `DISCONNECTED`. In-flight RPCs on any newer connection for the same `profile` remain completely undisturbed.
5. **Poison-Resilient State Locking**:
   - `Bus` accesses `Mutex<State>` via `unwrap_or_else(|e| e.into_inner())` so no single panic poisons the broker.

---

## 7. Method Namespaces

Control Bus v2 organizes browser automation primitives into four namespaces:

### `nav.*` — Navigation & History

| Method | `params` | `result` |
|---|---|---|
| `nav.goto` | `{"url": string, "wait_until"?: "commit" \| "domcontentloaded" \| "load", "timeout_ms"?: number}` | `{"url": string, "status": number \| null}` |
| `nav.reload` | `{"ignore_cache"?: boolean}` | `{"url": string}` |
| `nav.back` | `{}` | `{"navigated": boolean, "url": string}` |
| `nav.forward` | `{}` | `{"navigated": boolean, "url": string}` |
| `nav.wait_load` | `{"state"?: "domcontentloaded" \| "load", "timeout_ms"?: number}` | `{"url": string, "ready_state": string}` |

### `dom.*` — Zero-CDP DOM Queries & Geometry

| Method | `params` | `result` |
|---|---|---|
| `dom.query` | `{"selector": string, "all"?: boolean, "pierce_shadow"?: boolean}` | `{"found": boolean, "count": number, "nodes": [{"tag": string, "text": string, "rect": Rect, "attrs": object}]}` |
| `dom.rect` | `{"selector": string}` | `{"x": number, "y": number, "width": number, "height": number}` (or `{x, y, w, h}`) |
| `dom.bounds` | `{"selector": string}` | `{"x": number, "y": number, "w": number, "h": number, "visible": boolean, "viewport": {"w": number, "h": number, "dpr": number}}` |
| `dom.text` | `{"selector": string}` | `{"text": string}` |
| `dom.attr` | `{"selector": string, "name": string}` | `{"value": string \| null}` |
| `dom.wait_selector` | `{"selector": string, "visible"?: boolean, "timeout_ms"?: number}` | `{"found": boolean, "rect"?: Rect}` |

### `page.*` — Page State, Geometry & Cookies

| Method | `params` | `result` |
|---|---|---|
| `page.info` | `{}` | `{"url": string, "title": string, "ready_state": string}` |
| `page.title` | `{}` | `{"title": string}` |
| `page.metrics` | `{}` | `{"screen_x": number, "screen_y": number, "outer_w": number, "outer_h": number, "inner_w": number, "inner_h": number, "dpr": number, "scroll_x": number, "scroll_y": number}` |
| `page.cookies` | `{"urls"?: string[]}` | `{"cookies": Cookie[]}` |
| `page.set_cookies` | `{"cookies": Cookie[]}` | `{"applied": number}` |
| `page.eval` | `{"expression": string}` | `{"value": any}` |

### `tab.*` — Tab & Window Management

| Method | `params` | `result` |
|---|---|---|
| `tab.list` | `{}` | `{"tabs": [{"tab_id": string, "url": string, "title": string, "active": boolean}]}` |
| `tab.new` | `{"url"?: string, "activate"?: boolean}` | `{"tab_id": string}` |
| `tab.close` | `{"tab_id"?: string}` | `{"closed": boolean}` |
| `tab.focus` | `{"tab_id"?: string}` | `{"focused": boolean}` |

---

## 8. Standard Error Codes

| Code | Meaning |
|---|---|
| `INVALID_PARAMS` | Missing, wrong-typed, or out-of-range method parameters. |
| `UNKNOWN_METHOD` | Method name is not implemented by the connected engine. |
| `NO_SUCH_TAB` | Specified `tab_id` does not exist or has already closed. |
| `NOT_FOUND` | Target selector or resource was not found on the page. |
| `TIMEOUT` | Browser-side operation (navigation, selector wait) exceeded `timeout_ms`. |
| `DISCONNECTED` | Browser socket reached EOF before replying (generated by the Launcher on member disconnect). |
| `INTERNAL_ERROR` | Unexpected browser-side execution failure. |

---

## 9. Launcher HTTP API & Tauri IPC Integration

All HTTP endpoints below live under the authenticated local Launcher API (`127.0.0.1:<api_port>`, Bearer JWT + loopback `Host` / `Origin` / `Sec-Fetch-Site` boundary guards, documented in `openapi.yaml`).

### Launch with Zero-CDP (`POST /profiles/:id/start`)

Pass `"zero_cdp": true` to force `enable_cdp = false` (omitting `--remote-debugging-port` and `--shardx-automation`) while keeping `--shardx-bus` active. Optional `"control_mode"` accepts `"auto" | "os_input" | "motion_cdp"` (validated via `ControlMode::from_str`) and is echoed alongside `"zero_cdp"` in the response.

```json
POST /profiles/<id>/start
{"zero_cdp": true, "control_mode": "os_input"}
```

### Capability Discovery (`GET /profiles/:id/control` & Tauri `get_control_capabilities`)

Returns live transport & OS-input readiness for a profile:

```json
{
  "profile_id": "p-123",
  "running": true,
  "pid": 18420,
  "cdp_enabled": false,
  "cdp_ws_url": null,
  "bus_connected": true,
  "bus_rpc_v2": true,
  "os_input_available": true,
  "os_input_backend": "win32",
  "recommended_mode": "os_input"
}
```

- `os_input_backend`: `"win32"` (Windows), `"linux"` (Linux), or `"unsupported"`.
- `recommended_mode`: `"os_input"` when the profile is running as a visible desktop browser with OS input available, otherwise `"motion_cdp"`.
- Tauri frontend command: `invoke("get_control_capabilities", { profileId })`.

### Native OS Input Endpoints (`POST /profiles/:id/input/*`)

| Endpoint | Body | Description |
|---|---|---|
| `POST /profiles/:id/input/move` | `{ x, y, target_width?, viewport_offset_x?, viewport_offset_y?, dpr? }` | 250 Hz Sigma-Lognormal relative pointer glide |
| `POST /profiles/:id/input/click` | `{ x, y, button?, click_count?, target_width?, viewport_offset_x?, viewport_offset_y?, dpr? }` | Human glide + click (`left`\|`right`\|`middle`, `click_count` `1..=3`) |
| `POST /profiles/:id/input/drag` | `{ from_x, from_y, to_x, to_y, button?, viewport_offset_x?, viewport_offset_y?, dpr? }` | Press-hold-drag-release trajectory |
| `POST /profiles/:id/input/type` | `{ text }` | Hardware scancode typing with human IKI/hold timing |
| `POST /profiles/:id/input/key` | `{ key, modifiers? }` | Single key or modifier chord |
| `POST /profiles/:id/input/scroll` | `{ x, y, dx, dy, viewport_offset_x?, viewport_offset_y?, dpr? }` | Discrete OS wheel detents at `(x, y)` |

Error status codes are deterministic JSON:
- `400 Bad Request`: malformed JSON, non-finite coordinates, invalid `button`/`click_count`, empty `text`/`key`, non-positive `dpr`/`target_width`.
- `404 Not Found`: unknown profile.
- `409 Conflict`: profile is not running (`PROFILE_NOT_RUNNING`), lacks a valid PID, or has no visible desktop window (`OS_INPUT_WINDOW_UNAVAILABLE`).
- `501 Not Implemented`: host OS has no native OS-input backend (`OS_INPUT_UNSUPPORTED`).

### Control Bus v2 RPC Bridge (`POST /profiles/:id/bus/rpc` & Tauri `bus_rpc_call`)

```json
POST /profiles/<id>/bus/rpc
{"method": "dom.rect", "params": {"selector": "#submit"}, "tab_id": "tab-1", "timeout_ms": 5000}
```

- `timeout_ms` defaults to `10000` and is clamped to `[1, 60000]`.
- `200 OK`: `{"ok": true, "result": ...}`.
- `400 Bad Request`: empty `method` (`INVALID_PARAMS`).
- `409 Conflict`: browser is disconnected or speaks only Bus v1 (`{"ok": false, "error": {"code": "BUS_RPC_UNSUPPORTED", "message": "..."}}`).
- `502 Bad Gateway`: browser returned an RPC error (preserving remote `code`/`message`) or disconnected mid-call (`DISCONNECTED`).
- `504 Gateway Timeout`: call exceeded `timeout_ms` (`TIMEOUT`).
- Tauri frontend command: `invoke("bus_rpc_call", { profileId, method, params, tabId, timeoutMs })`.

---

## 10. Automation Runner Integration & Control Mode Precedence

`src-tauri/src/runner.rs` integrates Control Bus v2 and `OsInputDriver` with backward-compatible Stealth CDP fallback:

1. **Control Mode Precedence**:
   - Per-step parameter (`controlMode` / `control_mode`, supporting `{{var}}` expansion)
   - Environment variable `SHARDX_CONTROL_MODE`
   - Persisted `settings.default_control_mode` (`"auto" | "os_input" | "motion_cdp"`)
   - Default fallback: `motion_cdp`
2. **Interactive Block Coverage**:
   - All desktop interactive blocks (`click`, `doubleClick`, `rightClick`, `hover`, `move`, `drag`, `swipe`, `scroll`, `type`, `press`, `pressKey`, `clear`) dispatch through the `InputDriver` trait (`OsInputDriver` or `MotionCdpDriver`).
3. **Zero-CDP Page Helpers (`Bus::rpc` → Stealth CDP Fallback)**:
   - When `bus_now()` has `supports_rpc(profile)` and no CDP session is attached (or the step explicitly selects `os_input`), the runner resolves element geometry via `Bus::rpc_dom_rect` (`dom.rect` → `dom.bounds` → `dom.query` fallback on `UNKNOWN_METHOD`), navigates via `Bus::rpc_nav_goto` (`nav.goto`), and reads viewport metrics/URL/text via `page.metrics` / `page.info` / `dom.text`.
   - When no Bus v2 member is connected (or CDP is attached under default mode), the runner falls back cleanly to scoped Stealth CDP (`DOM.enable`/`DOM.disable`, `Page.navigate`, `Motion.*`).

```mermaid
flowchart LR
  Step["Runner Step (goto / click / hover / type / pressKey / scroll)"] --> Mode{"Control Mode\n(step > env > settings > motion_cdp)"}
  Mode -->|"os_input (or auto on visible desktop)"| InputOS["OsInputDriver (SendInput / Linux)"]
  Mode -->|"motion_cdp (or headless/mobile)"| InputCDP["MotionCdpDriver (Motion.*)"]
  Step --> PageQ{"Bus v2 supports_rpc\nand (Zero-CDP or os_input)?"}
  PageQ -->|Yes| BusRPC["Control Bus v2 RPC\n(dom.rect / dom.query / nav.goto / page.metrics)"]
  PageQ -->|No| StealthCDP["Stealth CDP Fallback\n(scoped DOM.enable + Page.navigate)"]
```
