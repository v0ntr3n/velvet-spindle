# `shardx-zero-cdp-mcp`

Standalone, single-binary Rust MCP server for **ShardBrowser Launcher** with **zero CDP** (`--remote-debugging-port` is never opened), **zero Node.js / `patchright` / Playwright**, and **zero `MOUSEEVENTF_ABSOLUTE`**.

## How It Works

1. **Auto HS256 JWT Auth**: Reads `api_port` and `api_secret` from `%APPDATA%\shardx-launcher\settings.json` (or `$XDG_CONFIG_HOME/shardx-launcher/settings.json`) and mints short-lived 120s HS256 JWTs in memory. Loopback-only (`127.0.0.1`, `localhost`, `::1`) unless `SHARDX_ALLOW_REMOTE=1`.
2. **Native OS Input (250 Hz Relative)**: Calls the Launcher's `/profiles/:id/input/*` endpoints (Win32 `SendInput` relative + `KEYEVENTF_SCANCODE` / Linux `uinput`/`ydotool`/`xdotool`).
3. **Control Bus v2 RPC**: Calls `/profiles/:id/bus/rpc` when connected to a v2 engine (`nav.*`, `dom.*`, `page.*`, `tab.*`).
4. **OS-Level Window Capture**: Captures the live ShardX window by PID via Win32 `PrintWindow(PW_RENDERFULLCONTENT)` (or X11 `xdotool` + `import` on Linux), with optional CSS coordinate grid overlay (`grid: true`) so vision models can read exact `(x, y)` click coordinates.

## Build & Self-Check

```powershell
cargo build --release --manifest-path crates/shardx-zero-cdp-mcp/Cargo.toml
.\crates\shardx-zero-cdp-mcp\target\release\shardx-zero-cdp-mcp.exe --self-check
```

## MCP Client Configuration

### Antigravity (`~/.gemini/config/mcp_config.json`)

```json
{
  "mcpServers": {
    "shardx-stealth": {
      "command": "C:\\Users\\<USER>\\Downloads\\ShardBrowser-Full-win-x64\\shardx-zero-cdp-mcp.exe",
      "args": [],
      "env": {
        "SHARDX_LAUNCHER_BIN": "C:\\Users\\<USER>\\Downloads\\ShardBrowser-Full-win-x64\\ShardBrowser-Launcher.exe"
      }
    }
  }
}
```

No Bearer token is required in `mcp_config.json` as long as `settings.json` exists locally and has the local API enabled.

### Optional Environment Variables

| Variable | Default | Purpose |
|---|---|---|
| `SHARDX_API` | `http://127.0.0.1:<api_port>` | Override Launcher API URL (loopback-only unless `SHARDX_ALLOW_REMOTE=1`) |
| `SHARDX_TOKEN` | auto HS256 JWT | Explicit Bearer token override |
| `SHARDX_SETTINGS_PATH` | OS config `shardx-launcher/settings.json` | Custom `settings.json` path |
| `SHARDX_LAUNCHER_BIN` | auto-discovered next to exe / Downloads | Binary used by `launcher_ensure_running` |
| `SHARDX_ALLOW_REMOTE` | unset (`0`) | Set to `1` to allow non-loopback `SHARDX_API` |

## Typical Zero-CDP Agent Flow

1. `launcher_ensure_running` → confirms Launcher API is up.
2. `start_profile_zero_cdp(profile_id)` → launches ShardX with `zero_cdp: true`, `cdp: false`, `control_mode: "os_input"`.
3. `os_navigate(profile_id, "https://example.com")` → uses Control Bus v2 `nav.goto` if available, else human `Ctrl+L` → type → `Enter`.
4. `window_screenshot(profile_id, grid: true)` → returns PNG with CSS coordinate grid + `css_width`, `css_height`, `dpr`.
5. `os_click(profile_id, x, y)` / `os_type(profile_id, text)` / `os_scroll(profile_id, x, y, dy)`.
6. `stop_profile(profile_id)` → closes browser cleanly.

## Tools (24)

- **Launcher**: `launcher_status`, `launcher_ensure_running`
- **Profiles (Zero-CDP)**: `list_profiles`, `get_profile`, `create_profile`, `delete_profile`, `list_running`, `start_profile_zero_cdp`, `stop_profile`, `control_status`
- **Observation**: `window_info`, `window_screenshot`
- **OS Input**: `os_move`, `os_click`, `os_drag`, `os_type`, `os_key`, `os_scroll`, `os_navigate`
- **Control Bus v2**: `bus_rpc`
- **Proxies & Cookies**: `list_proxies`, `add_proxy`, `export_cookies`, `import_cookies`
