"""HTTP client for the ShardBrowser Launcher Zero-CDP Control Plane.

Endpoints:
  GET  /profiles/:id/control
  POST /profiles/:id/input/{move,click,drag,type,key,scroll}
  POST /profiles/:id/bus/rpc

Pure Python standard library (`http.client`, `urllib.parse`, `json`, `socket`) —
zero external runtime dependencies.
"""
from __future__ import annotations

import http.client
import json
import math
import socket
import urllib.parse
from dataclasses import dataclass
from typing import Any, Mapping, Optional, Sequence

CONTROL_MODES: tuple[str, ...] = ("auto", "os_input", "motion_cdp")
DEFAULT_LAUNCHER_API_URL = "http://127.0.0.1:40325"
DEFAULT_OS_INPUT_TIMEOUT = 30.0
DEFAULT_BUS_RPC_TIMEOUT_MS = 10_000
MAX_BUS_RPC_TIMEOUT_MS = 60_000


class OsInputError(RuntimeError):
    """Error raised when a Launcher OS-Input / Control API call fails."""

    def __init__(
        self,
        message: str,
        *,
        status: Optional[int] = None,
        code: Optional[str] = None,
        body: Any = None,
    ) -> None:
        super().__init__(message)
        self.status = status
        self.code = code
        self.body = body


@dataclass
class ProfileControlStatus:
    """Live control capabilities reported by `GET /profiles/:id/control`."""

    profile_id: str
    running: bool
    pid: Optional[int]
    cdp_enabled: bool
    cdp_ws_url: Optional[str]
    bus_connected: bool
    bus_rpc_v2: bool
    os_input_available: bool
    os_input_backend: str
    recommended_mode: str

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "ProfileControlStatus":
        pid_raw = data.get("pid")
        pid = int(pid_raw) if isinstance(pid_raw, int) and not isinstance(pid_raw, bool) else None
        cdp_ws = data.get("cdp_ws_url")
        return cls(
            profile_id=str(data.get("profile_id", "")),
            running=bool(data.get("running", False)),
            pid=pid,
            cdp_enabled=bool(data.get("cdp_enabled", False)),
            cdp_ws_url=str(cdp_ws) if isinstance(cdp_ws, str) else None,
            bus_connected=bool(data.get("bus_connected", False)),
            bus_rpc_v2=bool(data.get("bus_rpc_v2", False)),
            os_input_available=bool(data.get("os_input_available", False)),
            os_input_backend=str(data.get("os_input_backend", "unsupported")),
            recommended_mode=str(data.get("recommended_mode", "motion_cdp")),
        )


def _encode_profile_id(profile_id: str) -> str:
    if not isinstance(profile_id, str) or not profile_id.strip():
        raise ValueError("profile_id must be a non-empty string")
    return urllib.parse.quote(profile_id, safe="")


def _check_finite(value: object, name: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f"{name} must be a finite number")
    num = float(value)
    if not math.isfinite(num):
        raise ValueError(f"{name} must be a finite number")
    return num


def _add_optional_finite(target: dict[str, Any], key: str, value: Optional[float]) -> None:
    if value is not None:
        target[key] = _check_finite(value, key)


def _extract_error(data: Any, status: int) -> tuple[str, Optional[str]]:
    if isinstance(data, Mapping):
        raw_top_code = data.get("code")
        top_code = str(raw_top_code) if isinstance(raw_top_code, str) and raw_top_code.strip() else None
        err = data.get("error")
        if isinstance(err, str) and err.strip():
            return err, top_code
        if isinstance(err, Mapping):
            raw_code = err.get("code")
            code = str(raw_code) if raw_code is not None and str(raw_code) else None
            raw_msg = err.get("message")
            msg = raw_msg if isinstance(raw_msg, str) and raw_msg.strip() else None
            if code and msg:
                return f"{code}: {msg}", code
            if msg:
                return msg, code
            if code:
                return code, code
    if isinstance(data, str):
        snippet = " ".join(data.split())[:200]
        if snippet:
            return f"HTTP {status}: {snippet}", None
    return f"HTTP {status}", None


class OsInputClient:
    """Synchronous HTTP client for the ShardBrowser Launcher Zero-CDP Control Plane."""

    def __init__(
        self,
        base_url: str = DEFAULT_LAUNCHER_API_URL,
        *,
        token: str = "",
        timeout: float = DEFAULT_OS_INPUT_TIMEOUT,
    ) -> None:
        parsed = urllib.parse.urlparse(base_url.rstrip("/"))
        if parsed.scheme not in ("http", "https") or not parsed.hostname:
            raise ValueError(f"invalid base_url: {base_url!r}")
        if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not math.isfinite(float(timeout)) or float(timeout) <= 0:
            raise ValueError("timeout must be a positive finite number")
        self.base_url = base_url.rstrip("/")
        self._scheme = parsed.scheme
        self._host = parsed.hostname
        self._port = parsed.port or (443 if parsed.scheme == "https" else 80)
        self._base_path = parsed.path.rstrip("/")
        self._token = token
        self._timeout = float(timeout)

    def control_status(self, profile_id: str) -> ProfileControlStatus:
        """Query `GET /profiles/:id/control` for a profile's live control capabilities."""
        enc = _encode_profile_id(profile_id)
        data = self._request("GET", f"/profiles/{enc}/control")
        if not isinstance(data, Mapping):
            raise OsInputError(f"GET /profiles/{enc}/control → unexpected response body", body=data)
        return ProfileControlStatus.from_dict(data)

    def move(
        self,
        profile_id: str,
        x: float,
        y: float,
        *,
        target_width: Optional[float] = None,
        viewport_offset_x: Optional[float] = None,
        viewport_offset_y: Optional[float] = None,
        dpr: Optional[float] = None,
    ) -> dict[str, Any]:
        """Move the OS cursor to viewport coordinates `(x, y)`."""
        enc = _encode_profile_id(profile_id)
        body: dict[str, Any] = {
            "x": _check_finite(x, "x"),
            "y": _check_finite(y, "y"),
        }
        _add_optional_finite(body, "target_width", target_width)
        _add_optional_finite(body, "viewport_offset_x", viewport_offset_x)
        _add_optional_finite(body, "viewport_offset_y", viewport_offset_y)
        _add_optional_finite(body, "dpr", dpr)
        res = self._request("POST", f"/profiles/{enc}/input/move", body)
        return res if isinstance(res, dict) else {"result": res}

    def click(
        self,
        profile_id: str,
        x: float,
        y: float,
        *,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
        target_width: Optional[float] = None,
        viewport_offset_x: Optional[float] = None,
        viewport_offset_y: Optional[float] = None,
        dpr: Optional[float] = None,
    ) -> dict[str, Any]:
        """Move and click at viewport coordinates `(x, y)` via native OS input."""
        enc = _encode_profile_id(profile_id)
        body: dict[str, Any] = {
            "x": _check_finite(x, "x"),
            "y": _check_finite(y, "y"),
        }
        if button is not None:
            body["button"] = button
        if click_count is not None:
            if isinstance(click_count, bool) or not isinstance(click_count, int) or not 1 <= click_count <= 3:
                raise ValueError("click_count must be an integer 1..3")
            body["click_count"] = click_count
        _add_optional_finite(body, "target_width", target_width)
        _add_optional_finite(body, "viewport_offset_x", viewport_offset_x)
        _add_optional_finite(body, "viewport_offset_y", viewport_offset_y)
        _add_optional_finite(body, "dpr", dpr)
        res = self._request("POST", f"/profiles/{enc}/input/click", body)
        return res if isinstance(res, dict) else {"result": res}

    def drag(
        self,
        profile_id: str,
        from_x: float,
        from_y: float,
        to_x: float,
        to_y: float,
        *,
        button: Optional[str] = None,
        viewport_offset_x: Optional[float] = None,
        viewport_offset_y: Optional[float] = None,
        dpr: Optional[float] = None,
    ) -> dict[str, Any]:
        """Drag from `(from_x, from_y)` to `(to_x, to_y)` via native OS input."""
        enc = _encode_profile_id(profile_id)
        body: dict[str, Any] = {
            "from_x": _check_finite(from_x, "from_x"),
            "from_y": _check_finite(from_y, "from_y"),
            "to_x": _check_finite(to_x, "to_x"),
            "to_y": _check_finite(to_y, "to_y"),
        }
        if button is not None:
            body["button"] = button
        _add_optional_finite(body, "viewport_offset_x", viewport_offset_x)
        _add_optional_finite(body, "viewport_offset_y", viewport_offset_y)
        _add_optional_finite(body, "dpr", dpr)
        res = self._request("POST", f"/profiles/{enc}/input/drag", body)
        return res if isinstance(res, dict) else {"result": res}

    def type_text(self, profile_id: str, text: str) -> dict[str, Any]:
        """Type text into the focused element via native OS input."""
        enc = _encode_profile_id(profile_id)
        if not isinstance(text, str) or len(text) == 0:
            raise ValueError("text must be a non-empty string")
        res = self._request("POST", f"/profiles/{enc}/input/type", {"text": text})
        return res if isinstance(res, dict) else {"result": res}

    # Alias matching Node SDK naming
    type = type_text

    def key(
        self,
        profile_id: str,
        key: str,
        *,
        modifiers: Optional[Sequence[str]] = None,
    ) -> dict[str, Any]:
        """Press a key (with optional modifier list) via native OS input."""
        enc = _encode_profile_id(profile_id)
        if not isinstance(key, str) or not key.strip():
            raise ValueError("key must be a non-empty string")
        body: dict[str, Any] = {"key": key}
        if modifiers is not None:
            body["modifiers"] = list(modifiers)
        res = self._request("POST", f"/profiles/{enc}/input/key", body)
        return res if isinstance(res, dict) else {"result": res}

    def scroll(
        self,
        profile_id: str,
        x: float,
        y: float,
        dx: float,
        dy: float,
        *,
        viewport_offset_x: Optional[float] = None,
        viewport_offset_y: Optional[float] = None,
        dpr: Optional[float] = None,
    ) -> dict[str, Any]:
        """Scroll the mouse wheel by `(dx, dy)` at viewport coordinates `(x, y)`."""
        enc = _encode_profile_id(profile_id)
        body: dict[str, Any] = {
            "x": _check_finite(x, "x"),
            "y": _check_finite(y, "y"),
            "dx": _check_finite(dx, "dx"),
            "dy": _check_finite(dy, "dy"),
        }
        _add_optional_finite(body, "viewport_offset_x", viewport_offset_x)
        _add_optional_finite(body, "viewport_offset_y", viewport_offset_y)
        _add_optional_finite(body, "dpr", dpr)
        res = self._request("POST", f"/profiles/{enc}/input/scroll", body)
        return res if isinstance(res, dict) else {"result": res}

    def bus_rpc(
        self,
        profile_id: str,
        method: str,
        params: Optional[Mapping[str, Any]] = None,
        *,
        tab_id: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> Any:
        """Invoke `POST /profiles/:id/bus/rpc` and return the RPC `result`."""
        enc = _encode_profile_id(profile_id)
        if not isinstance(method, str) or not method.strip():
            raise ValueError("method must be a non-empty string")
        body: dict[str, Any] = {"method": method.strip()}
        if params is not None:
            body["params"] = dict(params)
        if tab_id is not None:
            body["tab_id"] = tab_id
        clamped_ms: Optional[int] = None
        if timeout_ms is not None:
            if isinstance(timeout_ms, bool) or not isinstance(timeout_ms, int) or timeout_ms <= 0:
                raise ValueError("timeout_ms must be a positive integer")
            clamped_ms = min(timeout_ms, MAX_BUS_RPC_TIMEOUT_MS)
            body["timeout_ms"] = clamped_ms

        req_timeout = max(
            self._timeout,
            ((clamped_ms if clamped_ms is not None else DEFAULT_BUS_RPC_TIMEOUT_MS) + 5_000) / 1000.0,
        )
        data = self._request("POST", f"/profiles/{enc}/bus/rpc", body, timeout=req_timeout)
        if isinstance(data, Mapping):
            if data.get("ok") is False:
                msg, code = _extract_error(data, 200)
                raise OsInputError(f"POST /profiles/{enc}/bus/rpc → {msg}", status=200, code=code, body=data)
            if "result" in data:
                return data["result"]
        return data

    def _request(
        self,
        method: str,
        path: str,
        body: Optional[Mapping[str, Any]] = None,
        *,
        timeout: Optional[float] = None,
    ) -> Any:
        eff_timeout = self._timeout if timeout is None else timeout
        full_path = f"{self._base_path}{path}"
        headers: dict[str, str] = {"Accept": "application/json"}
        if self._token:
            headers["Authorization"] = f"Bearer {self._token}"
        payload: Optional[bytes] = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            payload = json.dumps(body).encode("utf-8")

        conn_cls = (
            http.client.HTTPSConnection
            if self._scheme == "https"
            else http.client.HTTPConnection
        )
        conn = conn_cls(self._host, self._port, timeout=eff_timeout)
        try:
            conn.request(method, full_path, body=payload, headers=headers)
            resp = conn.getresponse()
            raw_bytes = resp.read()
            status = resp.status
            content_type = resp.getheader("Content-Type", "")
        except (socket.timeout, TimeoutError) as exc:
            raise OsInputError(
                f"{method} {path} → request timed out after {eff_timeout:.3f}s",
                code="TIMEOUT",
            ) from exc
        except (OSError, http.client.HTTPException) as exc:
            raise OsInputError(
                f"{method} {path} → network error: {exc}",
                code="NETWORK_ERROR",
            ) from exc
        finally:
            try:
                conn.close()
            except Exception:
                pass

        text = raw_bytes.decode("utf-8", errors="replace")
        data: Any = None
        json_ok = True
        if text:
            try:
                data = json.loads(text)
            except json.JSONDecodeError:
                json_ok = False
                data = text

        if status < 200 or status >= 300:
            msg, code = _extract_error(data, status)
            raise OsInputError(f"{method} {path} → {msg}", status=status, code=code, body=data)

        if not json_ok and "application/json" in content_type.lower():
            raise OsInputError(
                f"{method} {path} → invalid JSON response (HTTP {status})",
                status=status,
                code="INVALID_JSON",
                body=text,
            )

        return data
