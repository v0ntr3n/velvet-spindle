use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::capture::{capture_window, get_window_info, CaptureOptions};
use crate::client::LauncherClient;
use crate::{SERVER_NAME, VERSION};

const SUPPORTED_PROTOCOLS: &[&str] = &["2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL: &str = "2024-11-05";

fn text_content(val: Value) -> Value {
    let text = match val {
        Value::String(s) => s,
        other => serde_json::to_string_pretty(&other).unwrap_or_else(|_| other.to_string()),
    };
    json!({
        "content": [
            { "type": "text", "text": text }
        ]
    })
}

fn error_content(msg: impl Into<String>) -> Value {
    json!({
        "isError": true,
        "content": [
            { "type": "text", "text": msg.into() }
        ]
    })
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("missing required string argument '{key}'"))
}

fn req_f64(args: &Value, key: &str) -> Result<f64> {
    let v = args
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("missing required numeric argument '{key}'"))?;
    if !v.is_finite() {
        bail!("argument '{key}' must be a finite number");
    }
    Ok(v)
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn copy_opt_fields(dst: &mut Value, src: &Value, keys: &[&str]) {
    if let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) {
        for &k in keys {
            if let Some(v) = s.get(k) {
                if !v.is_null() {
                    d.insert(k.to_string(), v.clone());
                }
            }
        }
    }
}

pub fn tools_list() -> Value {
    json!([
        {
            "name": "launcher_status",
            "description": "Check ShardBrowser Launcher local API health, configured URL, and settings path (never exposes secrets).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "launcher_ensure_running",
            "description": "Ensure ShardBrowser Launcher is running with its local API responding; launches it detached if stopped.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "launcher_bin": { "type": "string", "description": "Optional explicit path to ShardBrowser-Launcher executable." },
                    "wait_secs": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Max seconds to wait for /health (default 15)." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "list_profiles",
            "description": "List all ShardBrowser profiles in the active space.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "get_profile",
            "description": "Get details for a single ShardBrowser profile by ID.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "create_profile",
            "description": "Create a new ShardBrowser profile with a fresh host-compatible fingerprint (or explicit fingerprint object).",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "platform": { "type": "string", "enum": ["windows", "macos", "linux", "android"], "description": "Fingerprint OS platform when generating a new fingerprint (default windows)." },
                    "real_gpu": { "type": "boolean", "description": "Use host real GPU instead of template GPU blocks." },
                    "notes": { "type": "string" },
                    "folder": { "type": "string" },
                    "proxy_id": { "type": "string" },
                    "proxy": { "type": "string", "description": "Inline proxy string (scheme://user:pass@host:port)." },
                    "color": { "type": "string" },
                    "refresh_rate": { "type": "integer", "minimum": 24, "maximum": 480 },
                    "extensions": { "type": "array", "items": { "type": "string" } },
                    "fingerprint": { "type": "object", "description": "Optional explicit fingerprint JSON object (skips /fingerprint/new)." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "delete_profile",
            "description": "Move a ShardBrowser profile to trash by ID.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "list_running",
            "description": "List currently running ShardBrowser profiles.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "start_profile_zero_cdp",
            "description": "Start a ShardBrowser profile strictly in Zero-CDP mode (zero_cdp=true, cdp=false, control_mode='os_input'). Never opens --remote-debugging-port or --shardx-automation.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "headless": { "type": "boolean", "description": "Defaults to false (OS input requires a visible desktop window)." },
                    "lean": { "type": "boolean" },
                    "password": { "type": "string", "description": "Optional password for a protected profile." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "stop_profile",
            "description": "Stop a running ShardBrowser profile cleanly.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "control_status",
            "description": "Query live Zero-CDP control capabilities (PID, CDP status, Bus v2 RPC, OS-input backend, recommended mode) for a profile.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "window_info",
            "description": "Inspect the running profile's OS window geometry, title, DPI, DPR, and CSS client dimensions without CDP.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "window_screenshot",
            "description": "Capture the running profile's OS window via PrintWindow(PW_RENDERFULLCONTENT) with zero CDP. Returns PNG image + CSS coordinate metadata; set grid=true to overlay readable CSS (x, y) coordinates.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "max_width": { "type": "integer", "minimum": 100, "maximum": 4096, "description": "Optional max image width in pixels (default 1280)." },
                    "grid": { "type": "boolean", "description": "Overlay a semi-transparent CSS coordinate grid with labels (default false)." },
                    "grid_step_css": { "type": "integer", "minimum": 25, "maximum": 500, "description": "CSS pixel spacing between grid lines when grid=true (default 100)." },
                    "save_path": { "type": "string", "description": "Optional local path to also write the PNG file." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_move",
            "description": "Move the mouse along a 250 Hz Sigma-Lognormal relative OS trajectory (no MOUSEEVENTF_ABSOLUTE, zero CDP).",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "x", "y"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "target_width": { "type": "number" },
                    "viewport_offset_x": { "type": "number" },
                    "viewport_offset_y": { "type": "number" },
                    "dpr": { "type": "number" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_click",
            "description": "Move with human 250 Hz kinematics and click via relative OS input (zero CDP).",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "x", "y"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "click_count": { "type": "integer", "minimum": 1, "maximum": 3 },
                    "target_width": { "type": "number" },
                    "viewport_offset_x": { "type": "number" },
                    "viewport_offset_y": { "type": "number" },
                    "dpr": { "type": "number" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_drag",
            "description": "Perform a human-timed drag gesture between two viewport coordinates via relative OS input (zero CDP).",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "from_x", "from_y", "to_x", "to_y"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "from_x": { "type": "number" },
                    "from_y": { "type": "number" },
                    "to_x": { "type": "number" },
                    "to_y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "viewport_offset_x": { "type": "number" },
                    "viewport_offset_y": { "type": "number" },
                    "dpr": { "type": "number" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_type",
            "description": "Type text using Dhakal human inter-key intervals and hardware scancodes (Unicode fallback for non-ASCII, zero CDP).",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "text"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "text": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_key",
            "description": "Press a key or modifier chord (e.g. key='l', modifiers=['Control']) via hardware scancodes (zero CDP).",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "key"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "key": { "type": "string" },
                    "modifiers": { "type": "array", "items": { "type": "string" } }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_scroll",
            "description": "Scroll with discrete +-120 inertial wheel ticks at (x, y) via OS input (zero CDP).",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "x", "y"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "dx": { "type": "number", "description": "Horizontal scroll delta (default 0)." },
                    "dy": { "type": "number", "description": "Vertical scroll delta (positive scrolls down)." },
                    "viewport_offset_x": { "type": "number" },
                    "viewport_offset_y": { "type": "number" },
                    "dpr": { "type": "number" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "os_navigate",
            "description": "Navigate a running Zero-CDP profile to an http(s) URL via Control Bus v2 nav.goto, falling back to Ctrl+L + os_type + Enter when v2 RPC is unavailable.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "url"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "url": { "type": "string" },
                    "tab_id": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 60000 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "bus_rpc",
            "description": "Invoke a Control Bus v2 RPC method (nav.*, dom.*, page.*, tab.*) on a running profile without CDP.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "method"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "method": { "type": "string" },
                    "params": { "type": "object" },
                    "tab_id": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 60000 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "list_proxies",
            "description": "List stored proxies in ShardBrowser Launcher (credentials omitted).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "add_proxy",
            "description": "Add a proxy entry to ShardBrowser Launcher (by 'proxy' string or host+port fields).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "proxy": { "type": "string" },
                    "kind": { "type": "string", "enum": ["socks5", "http", "https"] },
                    "host": { "type": "string" },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "username": { "type": "string" },
                    "password": { "type": "string" },
                    "name": { "type": "string" },
                    "country": { "type": "string" },
                    "notes": { "type": "string" },
                    "change_ip_url": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "export_cookies",
            "description": "Export cookies for a ShardBrowser profile.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id"],
                "properties": {
                    "profile_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "import_cookies",
            "description": "Import cookies into a stopped ShardBrowser profile.",
            "inputSchema": {
                "type": "object",
                "required": ["profile_id", "cookies"],
                "properties": {
                    "profile_id": { "type": "string" },
                    "cookies": { "type": "array", "items": { "type": "object" } }
                },
                "additionalProperties": false
            }
        }
    ])
}

async fn resolve_running_pid(client: &LauncherClient, profile_id: &str) -> Result<u32> {
    let status = client.control_status(profile_id).await?;
    if !status.running {
        bail!("profile '{profile_id}' is not running; call start_profile_zero_cdp first");
    }
    status
        .pid
        .filter(|&p| p > 0)
        .ok_or_else(|| anyhow!("profile '{profile_id}' is running but reported no OS PID"))
}

pub async fn call_tool(client: &LauncherClient, name: &str, args: &Value) -> Result<Value> {
    match name {
        "launcher_status" => {
            let api_base = client.auth().api_base().unwrap_or_else(|_| "<invalid>".into());
            let settings_path = client
                .auth()
                .settings_path()
                .map(|p| p.display().to_string());
            let health = client.health().await?;
            Ok(text_content(json!({
                "ok": true,
                "server": SERVER_NAME,
                "version": VERSION,
                "api_base": api_base,
                "settings_path": settings_path,
                "health": health,
            })))
        }
        "launcher_ensure_running" => {
            let bin = opt_str(args, "launcher_bin");
            let wait_secs = args
                .get("wait_secs")
                .and_then(Value::as_u64)
                .unwrap_or(15);
            Ok(text_content(client.ensure_launcher_running(bin, wait_secs).await?))
        }
        "list_profiles" => Ok(text_content(client.list_profiles().await?)),
        "get_profile" => {
            let id = req_str(args, "profile_id")?;
            Ok(text_content(client.get_profile(id).await?))
        }
        "create_profile" => {
            let name = req_str(args, "name")?;
            let real_gpu = args.get("real_gpu").and_then(Value::as_bool).unwrap_or(false);
            let fingerprint = if let Some(fp) = args.get("fingerprint") {
                if !fp.is_object() {
                    bail!("'fingerprint' must be an object");
                }
                fp.clone()
            } else {
                let platform = opt_str(args, "platform").or(Some("windows"));
                let generated = client.new_fingerprint(platform, real_gpu).await?;
                generated
                    .get("fingerprint")
                    .cloned()
                    .ok_or_else(|| anyhow!("missing 'fingerprint' in /fingerprint/new response"))?
            };
            let mut body = json!({
                "name": name,
                "fingerprint": fingerprint,
            });
            copy_opt_fields(
                &mut body,
                args,
                &[
                    "notes",
                    "folder",
                    "proxy_id",
                    "proxy",
                    "color",
                    "refresh_rate",
                    "extensions",
                    "real_gpu",
                ],
            );
            Ok(text_content(client.create_profile(body).await?))
        }
        "delete_profile" => {
            let id = req_str(args, "profile_id")?;
            Ok(text_content(client.delete_profile(id).await?))
        }
        "list_running" => Ok(text_content(client.list_running().await?)),
        "start_profile_zero_cdp" => {
            let id = req_str(args, "profile_id")?;
            let headless = args.get("headless").and_then(Value::as_bool);
            let lean = args.get("lean").and_then(Value::as_bool);
            let password = opt_str(args, "password");
            Ok(text_content(
                client
                    .start_profile_zero_cdp(id, headless, lean, password)
                    .await?,
            ))
        }
        "stop_profile" => {
            let id = req_str(args, "profile_id")?;
            Ok(text_content(client.stop_profile(id).await?))
        }
        "control_status" => {
            let id = req_str(args, "profile_id")?;
            let status = client.control_status(id).await?;
            Ok(text_content(serde_json::to_value(status)?))
        }
        "window_info" => {
            let id = req_str(args, "profile_id")?;
            let pid = resolve_running_pid(client, id).await?;
            let info = tokio::task::spawn_blocking(move || get_window_info(pid))
                .await
                .map_err(|e| anyhow!("window_info task failed: {e}"))??;
            Ok(text_content(serde_json::to_value(info)?))
        }
        "window_screenshot" => {
            let id = req_str(args, "profile_id")?;
            let pid = resolve_running_pid(client, id).await?;
            let max_width = match args.get("max_width").and_then(Value::as_u64) {
                Some(v) => Some((v as u32).clamp(100, 4096)),
                None => Some(1280),
            };
            let grid = args.get("grid").and_then(Value::as_bool).unwrap_or(false);
            let grid_step_css = args
                .get("grid_step_css")
                .and_then(Value::as_u64)
                .map(|v| (v as u32).clamp(25, 500))
                .unwrap_or(100);
            let save_path = opt_str(args, "save_path").map(PathBuf::from);
            let opts = CaptureOptions {
                max_width,
                grid,
                grid_step_css,
                save_path,
            };
            let captured = tokio::task::spawn_blocking(move || capture_window(pid, &opts))
                .await
                .map_err(|e| anyhow!("window_screenshot task failed: {e}"))??;
            let meta = serde_json::to_string_pretty(&captured)?;
            Ok(json!({
                "content": [
                    { "type": "text", "text": meta },
                    { "type": "image", "data": captured.png_base64, "mimeType": "image/png" }
                ]
            }))
        }
        "os_move" => {
            let id = req_str(args, "profile_id")?;
            let mut body = json!({
                "x": req_f64(args, "x")?,
                "y": req_f64(args, "y")?,
            });
            copy_opt_fields(
                &mut body,
                args,
                &["target_width", "viewport_offset_x", "viewport_offset_y", "dpr"],
            );
            Ok(text_content(client.os_move(id, body).await?))
        }
        "os_click" => {
            let id = req_str(args, "profile_id")?;
            let mut body = json!({
                "x": req_f64(args, "x")?,
                "y": req_f64(args, "y")?,
            });
            copy_opt_fields(
                &mut body,
                args,
                &[
                    "button",
                    "click_count",
                    "target_width",
                    "viewport_offset_x",
                    "viewport_offset_y",
                    "dpr",
                ],
            );
            Ok(text_content(client.os_click(id, body).await?))
        }
        "os_drag" => {
            let id = req_str(args, "profile_id")?;
            let mut body = json!({
                "from_x": req_f64(args, "from_x")?,
                "from_y": req_f64(args, "from_y")?,
                "to_x": req_f64(args, "to_x")?,
                "to_y": req_f64(args, "to_y")?,
            });
            copy_opt_fields(
                &mut body,
                args,
                &["button", "viewport_offset_x", "viewport_offset_y", "dpr"],
            );
            Ok(text_content(client.os_drag(id, body).await?))
        }
        "os_type" => {
            let id = req_str(args, "profile_id")?;
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing required string argument 'text'"))?;
            Ok(text_content(client.os_type(id, text).await?))
        }
        "os_key" => {
            let id = req_str(args, "profile_id")?;
            let key = req_str(args, "key")?;
            let modifiers = args
                .get("modifiers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                });
            Ok(text_content(client.os_key(id, key, modifiers).await?))
        }
        "os_scroll" => {
            let id = req_str(args, "profile_id")?;
            let mut body = json!({
                "x": req_f64(args, "x")?,
                "y": req_f64(args, "y")?,
                "dx": args.get("dx").and_then(Value::as_f64).unwrap_or(0.0),
                "dy": args.get("dy").and_then(Value::as_f64).unwrap_or(0.0),
            });
            copy_opt_fields(
                &mut body,
                args,
                &["viewport_offset_x", "viewport_offset_y", "dpr"],
            );
            Ok(text_content(client.os_scroll(id, body).await?))
        }
        "os_navigate" => {
            let id = req_str(args, "profile_id")?;
            let url = req_str(args, "url")?;
            let tab_id = opt_str(args, "tab_id");
            let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
            Ok(text_content(
                client.os_navigate(id, url, tab_id, timeout_ms).await?,
            ))
        }
        "bus_rpc" => {
            let id = req_str(args, "profile_id")?;
            let method = req_str(args, "method")?;
            let params = args.get("params").cloned();
            let tab_id = opt_str(args, "tab_id");
            let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
            Ok(text_content(
                client.bus_rpc(id, method, params, tab_id, timeout_ms).await?,
            ))
        }
        "list_proxies" => Ok(text_content(client.list_proxies().await?)),
        "add_proxy" => Ok(text_content(client.add_proxy(args.clone()).await?)),
        "export_cookies" => {
            let id = req_str(args, "profile_id")?;
            Ok(text_content(client.export_cookies(id).await?))
        }
        "import_cookies" => {
            let id = req_str(args, "profile_id")?;
            let cookies = args
                .get("cookies")
                .filter(|v| v.is_array())
                .cloned()
                .ok_or_else(|| anyhow!("missing required array argument 'cookies'"))?;
            Ok(text_content(client.import_cookies(id, cookies).await?))
        }
        unknown => bail!("unknown tool '{unknown}'"),
    }
}

fn negotiate_protocol(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested {
        for &supported in SUPPORTED_PROTOCOLS {
            if supported == req {
                return supported;
            }
        }
    }
    DEFAULT_PROTOCOL
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

/// Handles one parsed JSON-RPC 2.0 request. Returns `None` for notifications (no `id`).
pub async fn handle_message(client: &LauncherClient, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = match msg.get("method").and_then(Value::as_str) {
        Some(m) => m,
        None => {
            return id.map(|req_id| rpc_err(req_id, -32600, "Invalid Request: missing method"));
        }
    };
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    let req_id = match id {
        Some(i) => i,
        None => {
            // Notifications (e.g. notifications/initialized, notifications/cancelled) get no reply.
            return None;
        }
    };

    let response = match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = negotiate_protocol(requested);
            rpc_ok(
                req_id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": VERSION,
                    }
                }),
            )
        }
        "ping" => rpc_ok(req_id, json!({})),
        "tools/list" => rpc_ok(req_id, json!({ "tools": tools_list() })),
        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_err(req_id, -32602, "Invalid params: missing tool name"));
            };
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(client, tool_name, &tool_args).await {
                Ok(result) => rpc_ok(req_id, result),
                Err(err) => rpc_ok(req_id, error_content(format!("{err:#}"))),
            }
        }
        other => rpc_err(req_id, -32601, format!("Method not found: {other}")),
    };

    Some(response)
}

/// Runs the newline-delimited JSON-RPC 2.0 loop over arbitrary async streams.
pub async fn run_streams<R, W>(client: LauncherClient, reader: R, mut writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_message(&client, msg).await,
            Err(err) => Some(rpc_err(Value::Null, -32700, format!("Parse error: {err}"))),
        };
        if let Some(out) = resp {
            let mut serialized = serde_json::to_vec(&out)?;
            serialized.push(b'\n');
            writer.write_all(&serialized).await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

/// Runs the MCP server over process stdin/stdout (logs go exclusively to stderr).
pub async fn run_stdio(client: LauncherClient) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_streams(client, stdin, stdout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthProvider;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn mock_launcher() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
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
                    let hdr = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let req_line = hdr.lines().next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
                    let clen: usize = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + clen {
                        let n = match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let (status, body) = match (method, path) {
                        ("GET", "/health") => (200, r#"{"ok":true}"#),
                        ("POST", "/profiles/p1/start") => {
                            (200, r#"{"running":true,"zero_cdp":true,"cdp":null}"#)
                        }
                        ("POST", "/profiles/p1/input/click") => (200, r#"{"ok":true}"#),
                        ("POST", "/profiles/p1/bus/rpc") => {
                            (200, r#"{"ok":true,"result":{"found":true}}"#)
                        }
                        _ => (404, r#"{"error":"not found"}"#),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn stdio_jsonrpc_roundtrip_covers_all_24_tools() {
        let base = mock_launcher().await;
        let auth = AuthProvider::with_explicit(base, Some("tok".into()), None, false).unwrap();
        let client = LauncherClient::new(auth).unwrap();

        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"launcher_status","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"start_profile_zero_cdp","arguments":{"profile_id":"p1"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"os_click","arguments":{"profile_id":"p1","x":120,"y":240}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"bus_rpc","arguments":{"profile_id":"p1","method":"dom.query","params":{"selector":"h1"}}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"does_not_exist","arguments":{}}}"#,
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        run_streams(client, std::io::Cursor::new(input.into_bytes()), &mut output)
            .await
            .unwrap();

        let lines: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        // Notification produced no response, so 7 responses for 8 messages.
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], SERVER_NAME);

        let tools = lines[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 24);
        for t in tools {
            assert!(t["name"].is_string());
            assert!(t["description"].is_string());
            assert_eq!(t["inputSchema"]["type"], "object");
        }

        assert_eq!(lines[2]["id"], 3);
        assert!(lines[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"ok\": true"));

        assert_eq!(lines[3]["id"], 4);
        assert!(lines[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"zero_cdp\": true"));

        assert_eq!(lines[4]["id"], 5);
        assert_eq!(lines[4]["result"].get("isError"), None);

        assert_eq!(lines[5]["id"], 6);
        assert!(lines[5]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"found\": true"));

        assert_eq!(lines[6]["id"], 7);
        assert_eq!(lines[6]["result"]["isError"], true);
    }
}
