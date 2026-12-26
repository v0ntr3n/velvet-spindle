"""Minimal stdlib-only stealth CDP client (RFC 6455 over plain TCP sockets).

Enables ONLY `Page` persistently — never `Runtime.enable`, `Network.enable`,
`Performance.enable`, `Log.enable`, or `Target.setAutoAttach(waitForDebuggerOnStart=True)`.

`DOM.enable` (InspectorDOMAgent) is NEVER held open across idle browsing because
leaving it active slows DOM mutations 2.5x–5x (flagged by anti.bot `st-aut = 90`).
Instead, `DOM.*` commands and `with cdp.dom():` scopes enable `DOM` only for the
duration of the query and immediately call `DOM.disable` in `finally`.
"""
from __future__ import annotations

import base64
from contextlib import contextmanager
import hashlib
import json
import os
import socket
import struct
import time
import urllib.parse
from typing import Any, Iterator, Optional

_WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class StealthCdp:
    """Minimal stealth CDP client enabling only `Page` persistently and scoping `DOM`."""

    def __init__(self, sock: socket.socket, buf: bytearray, timeout: float = 30.0) -> None:
        self._sock = sock
        self._buf = buf
        self._timeout = timeout
        self._next_id = 0
        self._session_id: Optional[str] = None
        self._closed = False
        self._dom_depth = 0
        self._manual_dom_enabled = False

    @classmethod
    def connect(cls, cdp_url: str, *, timeout: float = 30.0) -> "StealthCdp":
        """Connect to a browser-level (`/devtools/browser/...`) or page-level
        (`/devtools/page/...`) CDP WebSocket URL and enable only `Page`
        persistently (`DOM` is enabled strictly on demand and disabled right after)."""
        u = urllib.parse.urlparse(cdp_url)
        if u.scheme != "ws":
            raise ValueError(f"StealthCdp only supports ws:// URLs, got {cdp_url!r}")
        host = u.hostname or "127.0.0.1"
        port = u.port or 80
        path = u.path or "/"
        if u.query:
            path = f"{path}?{u.query}"

        sock = socket.create_connection((host, port), timeout=timeout)
        sock.settimeout(timeout)
        try:
            key = base64.b64encode(os.urandom(16)).decode("ascii")
            expected_accept = base64.b64encode(
                hashlib.sha1((key + _WS_MAGIC).encode("ascii")).digest()
            ).decode("ascii")
            host_hdr = f"{host}:{port}" if u.port else host
            req = (
                f"GET {path} HTTP/1.1\r\n"
                f"Host: {host_hdr}\r\n"
                f"Upgrade: websocket\r\n"
                f"Connection: Upgrade\r\n"
                f"Sec-WebSocket-Key: {key}\r\n"
                f"Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode("ascii")
            sock.sendall(req)

            buf = bytearray()
            while b"\r\n\r\n" not in buf:
                chunk = sock.recv(4096)
                if not chunk:
                    raise ConnectionError(f"connect stealth CDP {cdp_url}: closed during handshake")
                buf.extend(chunk)
                if len(buf) > 65536:
                    raise ConnectionError(f"connect stealth CDP {cdp_url}: handshake header too large")

            hdr_end = buf.index(b"\r\n\r\n")
            raw_hdr = bytes(buf[:hdr_end]).decode("latin1")
            del buf[:hdr_end + 4]

            lines = raw_hdr.split("\r\n")
            status_line = lines[0] if lines else ""
            if " 101 " not in status_line and not status_line.endswith(" 101"):
                raise ConnectionError(f"connect stealth CDP {cdp_url}: unexpected HTTP response {status_line!r}")

            for line in lines[1:]:
                if ":" in line:
                    name, val = line.split(":", 1)
                    if name.strip().lower() == "sec-websocket-accept":
                        if val.strip() != expected_accept:
                            raise ConnectionError(f"connect stealth CDP {cdp_url}: invalid Sec-WebSocket-Accept")

            client = cls(sock, buf, timeout=timeout)
            if "/devtools/browser/" in path:
                targets = client._raw_send("Target.getTargets", {}, session_id=None, timeout=timeout)
                infos = targets.get("targetInfos") if isinstance(targets, dict) else []
                target_id = None
                if isinstance(infos, list):
                    for t in infos:
                        if isinstance(t, dict) and t.get("type") == "page" and isinstance(t.get("targetId"), str):
                            target_id = t["targetId"]
                            break
                if not target_id:
                    created = client._raw_send(
                        "Target.createTarget", {"url": "about:blank"}, session_id=None, timeout=timeout
                    )
                    target_id = created.get("targetId") if isinstance(created, dict) else None
                    if not isinstance(target_id, str) or not target_id:
                        raise RuntimeError("Target.createTarget returned no targetId")
                attached = client._raw_send(
                    "Target.attachToTarget",
                    {"targetId": target_id, "flatten": True},
                    session_id=None,
                    timeout=timeout,
                )
                sid = attached.get("sessionId") if isinstance(attached, dict) else None
                if not isinstance(sid, str) or not sid:
                    raise RuntimeError("Target.attachToTarget returned no sessionId")
                client._session_id = sid

            # Enable ONLY Page persistently — never Runtime.enable, Network.enable,
            # or persistent DOM.enable (which causes 2.5x–5x DOM mutation slowdown).
            client._raw_send("Page.enable", {}, session_id=client._session_id, timeout=timeout)
            return client
        except Exception:
            try:
                sock.close()
            except OSError:
                pass
            raise

    @property
    def session_id(self) -> Optional[str]:
        """The attached flattened target session id, when connected via a browser endpoint."""
        return self._session_id

    def navigate(self, url: str) -> dict[str, Any]:
        """Navigate the active page to `url` via `Page.navigate`."""
        return self.send("Page.navigate", {"url": url})

    @contextmanager
    def dom(self) -> Iterator["StealthCdp"]:
        """Context manager scoping `DOM.enable` -> DOM operations -> `DOM.disable`
        so multi-step DOM queries (`DOM.getDocument`, `DOM.querySelector`,
        `DOM.getBoxModel`) share valid `nodeId`s while always disabling `DOM`
        in `finally` (even on exception)."""
        should_toggle = self._dom_depth == 0 and not self._manual_dom_enabled
        if should_toggle:
            self._raw_send("DOM.enable", {}, session_id=self._session_id, timeout=self._timeout)
        self._dom_depth += 1
        try:
            yield self
        finally:
            self._dom_depth -= 1
            if self._dom_depth == 0 and not self._manual_dom_enabled:
                try:
                    self._raw_send("DOM.disable", {}, session_id=self._session_id, timeout=self._timeout)
                except Exception:
                    pass

    def send(self, method: str, params: Optional[dict[str, Any]] = None) -> dict[str, Any]:
        """Send an arbitrary CDP command and return its `result` dict.

        Browser-level `Browser.*` and `Target.*` commands omit `sessionId`;
        page-level commands (including `Page.*`, `DOM.*`, `Motion.*`) include it.

        Single `DOM.*` commands outside a `with cdp.dom():` scope are
        automatically wrapped in `DOM.enable` -> command -> `DOM.disable`
        (in `finally`) so `InspectorDOMAgent` is never left active.
        """
        payload = {} if params is None else params
        if method == "DOM.enable":
            res = self._raw_send(method, payload, session_id=self._session_id, timeout=self._timeout)
            self._manual_dom_enabled = True
            return res
        if method == "DOM.disable":
            self._manual_dom_enabled = False
            return self._raw_send(method, payload, session_id=self._session_id, timeout=self._timeout)
        if method.startswith("DOM.") and self._dom_depth == 0 and not self._manual_dom_enabled:
            with self.dom():
                return self._raw_send(method, payload, session_id=self._session_id, timeout=self._timeout)
        sid = None if (method.startswith("Browser.") or method.startswith("Target.")) else self._session_id
        return self._raw_send(method, payload, session_id=sid, timeout=self._timeout)

    def close(self) -> None:
        """Request `Browser.close` (best-effort) and close the underlying WebSocket."""
        if self._closed:
            return
        self._closed = True
        try:
            self._raw_send("Browser.close", {}, session_id=None, timeout=2.0)
        except Exception:
            pass
        try:
            self._send_frame(0x8, b"")
        except OSError:
            pass
        try:
            self._sock.close()
        except OSError:
            pass

    def __enter__(self) -> "StealthCdp":
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    # ---- low-level RFC 6455 transport ----

    def _raw_send(
        self,
        method: str,
        params: dict[str, Any],
        *,
        session_id: Optional[str],
        timeout: float,
    ) -> dict[str, Any]:
        self._next_id += 1
        req_id = self._next_id
        payload: dict[str, Any] = {"id": req_id, "method": method, "params": params}
        if session_id is not None:
            payload["sessionId"] = session_id
        self._send_frame(0x1, json.dumps(payload).encode("utf-8"))

        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"CDP {method} timed out")
            self._sock.settimeout(remaining)
            text = self._recv_text(deadline)
            msg = json.loads(text)
            if not isinstance(msg, dict) or msg.get("id") != req_id:
                continue  # skip async CDP events
            if "error" in msg:
                raise RuntimeError(f"CDP {method} error: {msg['error']!r}")
            res = msg.get("result")
            return res if isinstance(res, dict) else {}

    def _send_frame(self, opcode: int, data: bytes) -> None:
        fin_op = 0x80 | (opcode & 0x0F)
        n = len(data)
        if n < 126:
            header = struct.pack("!BB", fin_op, 0x80 | n)
        elif n < 65536:
            header = struct.pack("!BBH", fin_op, 0x80 | 126, n)
        else:
            header = struct.pack("!BBQ", fin_op, 0x80 | 127, n)
        mask = os.urandom(4)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(data))
        self._sock.sendall(header + mask + masked)

    def _read_exact(self, n: int, deadline: float) -> bytes:
        while len(self._buf) < n:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("CDP read timed out")
            self._sock.settimeout(remaining)
            chunk = self._sock.recv(max(4096, n - len(self._buf)))
            if not chunk:
                raise ConnectionError("CDP socket closed")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def _recv_text(self, deadline: float) -> str:
        fragments: list[bytes] = []
        while True:
            b1, b2 = self._read_exact(2, deadline)
            fin = bool(b1 & 0x80)
            opcode = b1 & 0x0F
            masked = bool(b2 & 0x80)
            length = b2 & 0x7F
            if length == 126:
                (length,) = struct.unpack("!H", self._read_exact(2, deadline))
            elif length == 127:
                (length,) = struct.unpack("!Q", self._read_exact(8, deadline))
            mask_key = self._read_exact(4, deadline) if masked else b""
            payload = self._read_exact(length, deadline) if length else b""
            if masked:
                payload = bytes(b ^ mask_key[i & 3] for i, b in enumerate(payload))

            if opcode == 0x9:  # Ping -> reply with Pong
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:  # Pong -> ignore
                continue
            if opcode == 0x8:  # Close
                try:
                    self._send_frame(0x8, b"")
                except OSError:
                    pass
                raise ConnectionError("CDP socket closed by peer")
            if opcode in (0x0, 0x1, 0x2):
                fragments.append(payload)
                if fin:
                    return b"".join(fragments).decode("utf-8")
