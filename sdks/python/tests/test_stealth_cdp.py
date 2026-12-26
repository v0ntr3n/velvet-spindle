"""Mock-WS tests for Python SDK StealthCdp: verifies ONLY Page.enable is sent on
connect (zero persistent DOM.enable, zero Runtime.enable, zero Network.enable),
scoped DOM.enable -> query -> DOM.disable (including on error), browser vs page
endpoints, Target.createTarget fallback, fragmented + >126-byte frames,
Ping/Pong, event skipping, CDP error propagation, and context manager cleanup.

Run: python3 -m unittest discover -s sdks/python/tests -p 'test_stealth_cdp.py' -v."""
import base64
import hashlib
import importlib.util
import json
import socket
import struct
import sys
import threading
import unittest
from pathlib import Path

MOD_PATH = Path(__file__).resolve().parents[1] / "shardx" / "stealth_cdp.py"
_spec = importlib.util.spec_from_file_location("shardx_stealth_cdp_test", MOD_PATH)
mod = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = mod
_spec.loader.exec_module(mod)
StealthCdp = mod.StealthCdp

_WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def _ws_frame(opcode: int, payload: bytes, *, fin: bool = True) -> bytes:
    b1 = (0x80 if fin else 0x00) | (opcode & 0x0F)
    n = len(payload)
    if n < 126:
        hdr = struct.pack("!BB", b1, n)
    elif n < 65536:
        hdr = struct.pack("!BBH", b1, 126, n)
    else:
        hdr = struct.pack("!BBQ", b1, 127, n)
    return hdr + payload


def _read_exact(sock: socket.socket, buf: bytearray, n: int) -> bytes:
    while len(buf) < n:
        chunk = sock.recv(4096)
        if not chunk:
            raise EOFError("client closed")
        buf.extend(chunk)
    out = bytes(buf[:n])
    del buf[:n]
    return out


def _read_client_frame(sock: socket.socket, buf: bytearray):
    b1, b2 = _read_exact(sock, buf, 2)
    opcode = b1 & 0x0F
    masked = bool(b2 & 0x80)
    length = b2 & 0x7F
    if length == 126:
        (length,) = struct.unpack("!H", _read_exact(sock, buf, 2))
    elif length == 127:
        (length,) = struct.unpack("!Q", _read_exact(sock, buf, 8))
    mask = _read_exact(sock, buf, 4) if masked else b""
    data = _read_exact(sock, buf, length) if length else b""
    if masked:
        data = bytes(b ^ mask[i & 3] for i, b in enumerate(data))
    return opcode, data


class _MockCdpServer:
    def __init__(self, path: str, *, existing_page: bool = True, fail_method=None, send_ping: bool = False):
        self.path = path
        self.existing_page = existing_page
        self.fail_method = fail_method
        self.send_ping = send_ping
        self.seen = []
        self.pongs = []
        self._srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._srv.bind(("127.0.0.1", 0))
        self._srv.listen(1)
        self.port = self._srv.getsockname()[1]
        self.url = f"ws://127.0.0.1:{self.port}{path}"
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _run(self):
        try:
            conn, _ = self._srv.accept()
        except OSError:
            return
        with conn:
            buf = bytearray()
            while b"\r\n\r\n" not in buf:
                chunk = conn.recv(4096)
                if not chunk:
                    return
                buf.extend(chunk)
            hdr_end = buf.index(b"\r\n\r\n")
            raw_hdr = bytes(buf[:hdr_end]).decode("latin1")
            del buf[:hdr_end + 4]
            key = ""
            for line in raw_hdr.split("\r\n")[1:]:
                if line.lower().startswith("sec-websocket-key:"):
                    key = line.split(":", 1)[1].strip()
            accept = base64.b64encode(hashlib.sha1((key + _WS_MAGIC).encode("ascii")).digest()).decode("ascii")
            conn.sendall((
                "HTTP/1.1 101 Switching Protocols\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
            ).encode("ascii"))

            while True:
                try:
                    opcode, data = _read_client_frame(conn, buf)
                except (EOFError, OSError):
                    break
                if opcode == 0x8:
                    break
                if opcode == 0xA:
                    self.pongs.append(data)
                    continue
                if opcode != 0x1:
                    continue
                req = json.loads(data.decode("utf-8"))
                method = req["method"]
                req_id = req["id"]
                self.seen.append((method, req.get("sessionId")))

                # Interleave async CDP event (and optional Ping) before replying.
                evt = json.dumps({"method": "Page.frameStartedLoading", "params": {"frameId": "F1"}}).encode("utf-8")
                conn.sendall(_ws_frame(0x1, evt))
                if self.send_ping and method == "Page.navigate":
                    conn.sendall(_ws_frame(0x9, b"hi"))

                if self.fail_method and method == self.fail_method:
                    err = json.dumps({"id": req_id, "error": {"code": -32000, "message": "boom"}}).encode("utf-8")
                    conn.sendall(_ws_frame(0x1, err))
                    continue

                if method == "Target.getTargets":
                    result = {"targetInfos": [{"targetId": "T1", "type": "page"}] if self.existing_page else []}
                elif method == "Target.createTarget":
                    result = {"targetId": "T_NEW"}
                elif method == "Target.attachToTarget":
                    result = {"sessionId": "S1"}
                elif method == "Page.navigate":
                    result = {"frameId": "F1", "loaderId": "L1"}
                elif method == "DOM.getDocument":
                    # >126 bytes and fragmented into 2 frames to exercise RFC 6455 reassembly.
                    result = {"root": {"nodeId": 1, "padding": "x" * 300}}
                    raw_resp = json.dumps({"id": req_id, "result": result}).encode("utf-8")
                    mid = len(raw_resp) // 2
                    conn.sendall(_ws_frame(0x1, raw_resp[:mid], fin=False))
                    conn.sendall(_ws_frame(0x0, raw_resp[mid:], fin=True))
                    continue
                else:
                    result = {}

                resp = json.dumps({"id": req_id, "result": result}).encode("utf-8")
                conn.sendall(_ws_frame(0x1, resp))
                if method == "Browser.close":
                    break

    def join(self):
        self._thread.join(timeout=3.0)
        self._srv.close()


class StealthCdpTest(unittest.TestCase):
    def test_browser_endpoint_enables_only_page_persistently_and_scopes_dom(self):
        srv = _MockCdpServer("/devtools/browser/test", send_ping=True)
        try:
            with StealthCdp.connect(srv.url) as cdp:
                self.assertEqual(cdp.session_id, "S1")
                nav = cdp.navigate("https://example.com")
                self.assertEqual(nav["frameId"], "F1")
                doc = cdp.send("DOM.getDocument", {})
                self.assertEqual(doc["root"]["nodeId"], 1)
                self.assertEqual(len(doc["root"]["padding"]), 300)
        finally:
            srv.join()

        methods = [m for m, _ in srv.seen]
        self.assertEqual(methods, [
            "Target.getTargets",
            "Target.attachToTarget",
            "Page.enable",
            "Page.navigate",
            "DOM.enable",
            "DOM.getDocument",
            "DOM.disable",
            "Browser.close",
        ])
        self.assertNotIn("Runtime.enable", methods)
        self.assertNotIn("Network.enable", methods)
        self.assertNotIn("Performance.enable", methods)
        self.assertNotIn("Log.enable", methods)
        self.assertEqual(srv.seen[2][1], "S1")
        self.assertEqual(srv.seen[3][1], "S1")
        self.assertEqual(srv.seen[4][1], "S1")
        self.assertEqual(srv.seen[5][1], "S1")
        self.assertEqual(srv.seen[6][1], "S1")
        self.assertIsNone(srv.seen[7][1], "Browser.close omits sessionId")
        self.assertEqual(srv.pongs, [b"hi"])

    def test_creates_target_when_missing_and_raises_on_cdp_error(self):
        srv = _MockCdpServer("/devtools/browser/empty", existing_page=False, fail_method="Motion.createPointer")
        try:
            cdp = StealthCdp.connect(srv.url)
            self.assertEqual(cdp.session_id, "S1")
            with self.assertRaisesRegex(RuntimeError, r"Motion\.createPointer error"):
                cdp.send("Motion.createPointer", {"x": 1, "y": 2})
            cdp.close()
        finally:
            srv.join()

        self.assertEqual([m for m, _ in srv.seen], [
            "Target.getTargets",
            "Target.createTarget",
            "Target.attachToTarget",
            "Page.enable",
            "Motion.createPointer",
            "Browser.close",
        ])

    def test_page_endpoint_skips_target_and_enables_only_page_on_connect(self):
        srv = _MockCdpServer("/devtools/page/test")
        try:
            with StealthCdp.connect(srv.url) as cdp:
                self.assertIsNone(cdp.session_id)
                cdp.navigate("https://example.com")
        finally:
            srv.join()

        self.assertEqual([m for m, _ in srv.seen], [
            "Page.enable",
            "Page.navigate",
            "Browser.close",
        ])
        self.assertTrue(all(sid is None for _, sid in srv.seen))

    def test_dom_disable_always_runs_on_error_and_batches_dom_context(self):
        srv = _MockCdpServer("/devtools/page/dom-err", fail_method="DOM.querySelector")
        try:
            with StealthCdp.connect(srv.url) as cdp:
                with self.assertRaisesRegex(RuntimeError, r"DOM\.querySelector error"):
                    cdp.send("DOM.querySelector", {"nodeId": 1, "selector": "#x"})
                with self.assertRaisesRegex(RuntimeError, r"DOM\.querySelector error"):
                    with cdp.dom():
                        doc = cdp.send("DOM.getDocument", {})
                        self.assertEqual(doc["root"]["nodeId"], 1)
                        cdp.send("DOM.querySelector", {"nodeId": 1, "selector": "#x"})
        finally:
            srv.join()

        self.assertEqual([m for m, _ in srv.seen], [
            "Page.enable",
            "DOM.enable",
            "DOM.querySelector",
            "DOM.disable",
            "DOM.enable",
            "DOM.getDocument",
            "DOM.querySelector",
            "DOM.disable",
            "Browser.close",
        ])


if __name__ == "__main__":
    unittest.main()
