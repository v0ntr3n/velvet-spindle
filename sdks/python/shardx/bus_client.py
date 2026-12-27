"""NDJSON-over-TCP Control Bus v2 protocol client matching `docs/control-bus-v2.md`.

Pure Python standard library (`socket`, `threading`, `json`) — zero extra deps.
Supports:
  • Loopback TCP (`127.0.0.1:<port>`) with `TCP_NODELAY`
  • Control Bus v2 `Hello` handshake (`protocol_version: 2`, `capabilities: ["rpc-v2"]`)
  • Thread-safe concurrent correlated RPCs with out-of-order reply resolution
  • Per-call timeouts without leaking pending waiters
  • Immediate EOF / disconnect failure of all in-flight RPCs + context-manager cleanup
"""
from __future__ import annotations

import json
import math
import socket
import threading
from dataclasses import dataclass
from typing import Any, Mapping, Optional, Sequence

BUS_PROTOCOL_VERSION = 2
BUS_CAPABILITY_RPC_V2 = "rpc-v2"
DEFAULT_BUS_TIMEOUT = 10.0
_MAX_LINE_BYTES = 16 * 1024 * 1024


class BusRpcError(RuntimeError):
    """Structured Control Bus v2 RPC error."""

    def __init__(self, code: str, message: str, *, rpc_id: Optional[str] = None) -> None:
        super().__init__(f"{code}: {message}" if message else code)
        self.code = code
        self.message = message
        self.rpc_id = rpc_id


@dataclass
class WindowBox:
    """Window geometry advertised in `Hello.win`."""

    w: int = 0
    h: int = 0
    max_w: int = 0
    max_h: int = 0
    fixed: bool = False

    def to_dict(self) -> dict[str, Any]:
        return {
            "w": int(self.w),
            "h": int(self.h),
            "max_w": int(self.max_w),
            "max_h": int(self.max_h),
            "fixed": bool(self.fixed),
        }


def normalize_rpc_id(raw: Any) -> Optional[str]:
    """Normalize a JSON RPC correlation id (non-empty str or int) to canonical str."""
    if isinstance(raw, str):
        return raw if raw else None
    if isinstance(raw, int) and not isinstance(raw, bool):
        return str(raw)
    return None


def is_v2_rpc_packet(obj: Any) -> bool:
    """Whether `obj` is a Control Bus v2 RPC packet (must never fan out as v1 action)."""
    if not isinstance(obj, Mapping):
        return False
    if obj.get("v") == 2 and not isinstance(obj.get("v"), bool):
        return True
    return "id" in obj and any(k in obj for k in ("method", "ok", "result", "error"))


def is_bus_action_packet(obj: Any) -> bool:
    """Whether `obj` is a v1 mirrored action packet (`t` present and not a v2 RPC)."""
    if not isinstance(obj, Mapping):
        return False
    if is_v2_rpc_packet(obj):
        return False
    return "t" in obj


def hello_supports_rpc(hello: Optional[Mapping[str, Any]]) -> bool:
    """Capability negotiation rule from `docs/control-bus-v2.md` §3."""
    if not isinstance(hello, Mapping):
        return False
    pv = hello.get("protocol_version")
    if isinstance(pv, int) and not isinstance(pv, bool) and pv >= 2:
        return True
    caps = hello.get("capabilities")
    return isinstance(caps, (list, tuple)) and BUS_CAPABILITY_RPC_V2 in caps


class _PendingWaiter:
    __slots__ = ("event", "result", "error")

    def __init__(self) -> None:
        self.event = threading.Event()
        self.result: Any = None
        self.error: Optional[BusRpcError] = None


class BusClient:
    """Thread-safe NDJSON-over-TCP Control Bus v2 client."""

    def __init__(self, sock: socket.socket, *, default_timeout: float = DEFAULT_BUS_TIMEOUT) -> None:
        self._sock = sock
        self._default_timeout = default_timeout
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._pending: dict[str, _PendingWaiter] = {}
        self._next_rpc_id = 0
        self._closed = False
        self._peer_hello: Optional[dict[str, Any]] = None
        self._reader = threading.Thread(target=self._read_loop, name="shardx-bus-reader", daemon=True)
        self._reader.start()

    @classmethod
    def connect(
        cls,
        port: int,
        *,
        host: str = "127.0.0.1",
        token: str = "",
        group: str = "default",
        profile: str = "",
        win: Optional[WindowBox] = None,
        quit: bool = True,
        protocol_version: int = BUS_PROTOCOL_VERSION,
        capabilities: Sequence[str] = (BUS_CAPABILITY_RPC_V2,),
        timeout: float = DEFAULT_BUS_TIMEOUT,
        send_hello: bool = True,
    ) -> "BusClient":
        """Connect to a Control Bus v2 TCP endpoint and send the NDJSON `Hello` handshake."""
        if isinstance(port, bool) or not isinstance(port, int) or not 1 <= port <= 65535:
            raise ValueError(f"port must be an integer 1..65535, got {port!r}")
        if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not math.isfinite(float(timeout)) or float(timeout) <= 0:
            raise ValueError("timeout must be a positive finite number")
        eff_timeout = float(timeout)
        try:
            sock = socket.create_connection((host, port), timeout=eff_timeout)
        except (socket.timeout, TimeoutError) as exc:
            raise BusRpcError("TIMEOUT", f"connect {host}:{port} timed out after {eff_timeout:.3f}s") from exc
        except OSError as exc:
            raise BusRpcError("DISCONNECTED", f"connect {host}:{port} failed: {exc}") from exc

        try:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        except OSError:
            pass
        # Blocking recv on dedicated reader thread; close() shuts down the socket to unblock.
        sock.settimeout(None)

        client = cls(sock, default_timeout=eff_timeout)
        if send_hello:
            hello_payload = {
                "hello": group,
                "token": token,
                "profile": profile,
                "win": (win or WindowBox()).to_dict(),
                "quit": bool(quit),
                "protocol_version": int(protocol_version),
                "capabilities": list(capabilities),
            }
            try:
                client.send_line(hello_payload)
            except Exception:
                client.close()
                raise
        return client

    @property
    def closed(self) -> bool:
        with self._lock:
            return self._closed

    @property
    def pending_count(self) -> int:
        with self._lock:
            return len(self._pending)

    @property
    def peer_hello(self) -> Optional[dict[str, Any]]:
        with self._lock:
            return dict(self._peer_hello) if self._peer_hello is not None else None

    def send_line(self, payload: Mapping[str, Any]) -> None:
        """Write one NDJSON object line onto the bus socket."""
        with self._lock:
            if self._closed:
                raise BusRpcError("DISCONNECTED", "control bus client is closed")
        encoded = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
        try:
            with self._write_lock:
                self._sock.sendall(encoded)
        except OSError as exc:
            self._fail_all(f"control bus write failed: {exc}")
            raise BusRpcError("DISCONNECTED", f"control bus write failed: {exc}") from exc

    def rpc(
        self,
        method: str,
        params: Optional[Mapping[str, Any]] = None,
        *,
        tab_id: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> Any:
        """Issue a correlated Control Bus v2 RPC call and wait for its `result`."""
        if not isinstance(method, str) or not method.strip():
            raise BusRpcError("INVALID_PARAMS", "method must be a non-empty string")
        eff_timeout = self._default_timeout if timeout is None else float(timeout)
        if eff_timeout <= 0 or not math.isfinite(eff_timeout):
            raise BusRpcError("INVALID_PARAMS", "timeout must be a positive finite number")

        waiter = _PendingWaiter()
        with self._lock:
            if self._closed:
                raise BusRpcError("DISCONNECTED", "control bus client is closed")
            self._next_rpc_id += 1
            rpc_id = str(self._next_rpc_id)
            self._pending[rpc_id] = waiter

        frame: dict[str, Any] = {
            "id": rpc_id,
            "method": method.strip(),
            "params": dict(params) if params is not None else {},
        }
        if tab_id:
            frame["tab_id"] = tab_id

        try:
            self.send_line(frame)
        except BusRpcError:
            with self._lock:
                self._pending.pop(rpc_id, None)
            raise

        if not waiter.event.wait(eff_timeout):
            with self._lock:
                self._pending.pop(rpc_id, None)
            raise BusRpcError("TIMEOUT", f"bus rpc '{method}' timed out after {eff_timeout:.3f}s", rpc_id=rpc_id)

        if waiter.error is not None:
            raise waiter.error
        return waiter.result

    def nav_goto(
        self,
        url: str,
        *,
        wait_until: Optional[str] = None,
        tab_id: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> Any:
        params: dict[str, Any] = {"url": url}
        if wait_until is not None:
            params["wait_until"] = wait_until
        if timeout is not None:
            params["timeout_ms"] = int(timeout * 1000)
        return self.rpc("nav.goto", params, tab_id=tab_id, timeout=timeout)

    def dom_query(
        self,
        selector: str,
        *,
        all: Optional[bool] = None,
        pierce_shadow: Optional[bool] = None,
        tab_id: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> Any:
        params: dict[str, Any] = {"selector": selector}
        if all is not None:
            params["all"] = bool(all)
        if pierce_shadow is not None:
            params["pierce_shadow"] = bool(pierce_shadow)
        return self.rpc("dom.query", params, tab_id=tab_id, timeout=timeout)

    def dom_bounds(
        self,
        selector: str,
        *,
        tab_id: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> Any:
        return self.rpc("dom.bounds", {"selector": selector}, tab_id=tab_id, timeout=timeout)

    def page_info(self, *, tab_id: Optional[str] = None, timeout: Optional[float] = None) -> Any:
        return self.rpc("page.info", {}, tab_id=tab_id, timeout=timeout)

    def page_metrics(self, *, tab_id: Optional[str] = None, timeout: Optional[float] = None) -> Any:
        return self.rpc("page.metrics", {}, tab_id=tab_id, timeout=timeout)

    def tab_list(self, *, timeout: Optional[float] = None) -> Any:
        return self.rpc("tab.list", {}, timeout=timeout)

    def close(self) -> None:
        """Close the TCP connection cleanly and fail any in-flight RPCs with `DISCONNECTED`."""
        self._fail_all("control bus client closed")
        try:
            self._sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self._sock.close()
        except OSError:
            pass
        if threading.current_thread() is not self._reader:
            self._reader.join(timeout=1.0)

    def __enter__(self) -> "BusClient":
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def _read_loop(self) -> None:
        buf = bytearray()
        try:
            while True:
                chunk = self._sock.recv(4096)
                if not chunk:
                    self._fail_all("control bus socket reached EOF")
                    return
                buf.extend(chunk)
                while True:
                    nl = buf.find(b"\n")
                    if nl == -1:
                        break
                    raw_line = bytes(buf[:nl])
                    del buf[: nl + 1]
                    line = raw_line.decode("utf-8", errors="replace").rstrip("\r").strip()
                    if line:
                        self._handle_line(line)
                if len(buf) > _MAX_LINE_BYTES:
                    self._fail_all(f"NDJSON line exceeded {_MAX_LINE_BYTES} bytes")
                    return
        except OSError as exc:
            self._fail_all(f"control bus socket error: {exc}")

    def _handle_line(self, line: str) -> None:
        try:
            parsed = json.loads(line)
        except json.JSONDecodeError:
            return
        if not isinstance(parsed, dict):
            return

        if isinstance(parsed.get("hello"), str):
            with self._lock:
                self._peer_hello = parsed
            return

        # Incoming RPC replies carry `id`, must NOT carry `method`, and include ok/result/error.
        if "method" in parsed:
            return
        if not any(k in parsed for k in ("ok", "result", "error")):
            return
        rpc_id = normalize_rpc_id(parsed.get("id"))
        if rpc_id is None:
            return

        with self._lock:
            waiter = self._pending.pop(rpc_id, None)
        if waiter is None:
            return

        raw_err = parsed.get("error")
        parsed_err: Optional[BusRpcError] = None
        if raw_err is not None:
            if isinstance(raw_err, Mapping):
                raw_code = raw_err.get("code")
                if isinstance(raw_code, str) and raw_code:
                    code = raw_code
                elif isinstance(raw_code, int) and not isinstance(raw_code, bool):
                    code = str(raw_code)
                else:
                    code = "RPC_ERROR"
                raw_msg = raw_err.get("message")
                message = raw_msg if isinstance(raw_msg, str) else json.dumps(raw_err)
                parsed_err = BusRpcError(code, message, rpc_id=rpc_id)
            else:
                parsed_err = BusRpcError("RPC_ERROR", str(raw_err), rpc_id=rpc_id)

        ok_val = parsed.get("ok")
        ok = ok_val if isinstance(ok_val, bool) else (parsed_err is None)
        if not ok or parsed_err is not None:
            waiter.error = parsed_err or BusRpcError("RPC_ERROR", "RPC failed", rpc_id=rpc_id)
        else:
            waiter.result = parsed.get("result")
        waiter.event.set()

    def _fail_all(self, reason: str) -> None:
        with self._lock:
            self._closed = True
            pending_items = list(self._pending.items())
            self._pending.clear()
        for rpc_id, waiter in pending_items:
            waiter.error = BusRpcError("DISCONNECTED", reason, rpc_id=rpc_id)
            waiter.event.set()
