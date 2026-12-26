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
import types
import unittest
from pathlib import Path

MOD_PATH = Path(__file__).resolve().parents[1] / "shardx" / "stealth_cdp.py"
_spec = importlib.util.spec_from_file_location("shardx_stealth_cdp_test", MOD_PATH)
mod = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = mod
_spec.loader.exec_module(mod)
StealthCdp = mod.StealthCdp

MOTION_PATH = Path(__file__).resolve().parents[1] / "shardx" / "motion.py"
_motion_spec = importlib.util.spec_from_file_location("shardx_motion_test", MOTION_PATH)
_motion_mod = importlib.util.module_from_spec(_motion_spec)
sys.modules[_motion_spec.name] = _motion_mod
_motion_spec.loader.exec_module(_motion_mod)
Motion = _motion_mod.Motion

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
                elif method.startswith("Motion."):
                    result = {"durationMs": 42}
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

    def test_closed_socket_guard_rejects_after_close(self):
        srv = _MockCdpServer("/devtools/page/closed-guard")
        try:
            cdp = StealthCdp.connect(srv.url)
            self.assertFalse(cdp.closed)
            cdp.close()
            self.assertTrue(cdp.closed)
            cdp.close()  # idempotent
            seen_at_close = len(srv.seen)
            with self.assertRaisesRegex(ConnectionError, r"closed"):
                cdp.send("Page.navigate", {"url": "https://a.test"})
            with self.assertRaisesRegex(ConnectionError, r"closed"):
                cdp.navigate("https://b.test")
            with self.assertRaisesRegex(ConnectionError, r"closed"):
                cdp.wait_for_load(timeout=0.2)
            with self.assertRaisesRegex(ConnectionError, r"closed"):
                with cdp.dom():
                    pass
            self.assertEqual(len(srv.seen), seen_at_close)
        finally:
            srv.join()

    def test_partial_handshake_closes_socket_on_failure(self):
        created_socks = []
        real_create = socket.create_connection

        def tracking_create(*args, **kwargs):
            s = real_create(*args, **kwargs)
            created_socks.append(s)
            return s

        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        port = srv.getsockname()[1]

        def serve():
            conn, _ = srv.accept()
            with conn:
                conn.recv(4096)
                # 101 missing Sec-WebSocket-Accept -> must reject and close socket
                conn.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n")

        t = threading.Thread(target=serve, daemon=True)
        t.start()
        orig = mod.socket.create_connection
        mod.socket.create_connection = tracking_create
        try:
            with self.assertRaisesRegex(ConnectionError, r"Sec-WebSocket-Accept"):
                StealthCdp.connect(f"ws://127.0.0.1:{port}/devtools/page/bad")
            self.assertEqual(len(created_socks), 1)
            self.assertEqual(created_socks[0].fileno(), -1, "socket must be closed after partial handshake error")
        finally:
            mod.socket.create_connection = orig
            t.join(timeout=2.0)
            srv.close()

    def test_wait_for_load_uses_page_events_ignores_subframes_and_resets(self):
        import time

        seen = []
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        port = srv.getsockname()[1]

        def serve():
            conn, _ = srv.accept()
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

                nav_count = 0
                while True:
                    try:
                        opcode, data = _read_client_frame(conn, buf)
                    except (EOFError, OSError):
                        break
                    if opcode == 0x8:
                        break
                    if opcode != 0x1:
                        continue
                    req = json.loads(data.decode("utf-8"))
                    method = req["method"]
                    req_id = req["id"]
                    seen.append(method)
                    if method == "Page.navigate":
                        nav_count += 1
                        if nav_count == 1:
                            # Fast load: events arrive before Page.navigate reply.
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.frameStartedLoading", "params": {"frameId": "TOP"}}).encode()))
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.domContentEventFired", "params": {"timestamp": 1}}).encode()))
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.loadEventFired", "params": {"timestamp": 2}}).encode()))
                            conn.sendall(_ws_frame(0x1, json.dumps({"id": req_id, "result": {"frameId": "TOP", "loaderId": "L1"}}).encode()))
                        elif nav_count == 2:
                            conn.sendall(_ws_frame(0x1, json.dumps({"id": req_id, "result": {"frameId": "TOP", "loaderId": "L2"}}).encode()))
                            time.sleep(0.02)
                            # Subframe stop must not satisfy wait_for_load.
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.frameStartedLoading", "params": {"frameId": "SUB"}}).encode()))
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.frameStoppedLoading", "params": {"frameId": "SUB"}}).encode()))
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.domContentEventFired", "params": {"timestamp": 3}}).encode()))
                            time.sleep(0.03)
                            conn.sendall(_ws_frame(0x1, json.dumps({"method": "Page.loadEventFired", "params": {"timestamp": 4}}).encode()))
                        else:
                            conn.sendall(_ws_frame(0x1, json.dumps({"id": req_id, "result": {"frameId": "TOP", "loaderId": "L3"}}).encode()))
                        continue
                    conn.sendall(_ws_frame(0x1, json.dumps({"id": req_id, "result": {}}).encode()))
                    if method == "Browser.close":
                        break

        t = threading.Thread(target=serve, daemon=True)
        t.start()
        try:
            with StealthCdp.connect(f"ws://127.0.0.1:{port}/devtools/page/load") as cdp:
                cdp.navigate("https://first.test")
                cdp.wait_for_load(timeout=0.5)

                cdp.navigate("https://second.test")
                cdp.wait_for_load(wait_until="domcontentloaded", timeout=0.5)
                cdp.wait_for_load(timeout=0.5)

                cdp.navigate("https://stalled.test")
                with self.assertRaisesRegex(TimeoutError, r"wait_for_load"):
                    cdp.wait_for_load(timeout=0.06)

            self.assertNotIn("Runtime.enable", seen)
            self.assertNotIn("Runtime.evaluate", seen)
        finally:
            t.join(timeout=2.0)
            srv.close()


class MotionFromCdpTest(unittest.IsolatedAsyncioTestCase):
    async def test_motion_from_cdp_drives_sync_stealth_cdp(self):
        srv = _MockCdpServer("/devtools/browser/motion")
        try:
            cdp = StealthCdp.connect(srv.url)
            motion = Motion.from_cdp(cdp)
            await motion.create_pointer(15, 25)
            self.assertEqual(await motion.glide_to(320, 240, target_width=120), 42)
            self.assertEqual(await motion.tap(), 42)
            self.assertEqual(await motion.enter_text("hello"), 42)
            self.assertEqual(await motion.wheel(120), 42)
            # detach() is a safe no-op for StealthCdp (caller still owns cdp.close()).
            await motion.detach()
            cdp.navigate("https://example.com")
            cdp.close()
        finally:
            srv.join()

        self.assertEqual(
            srv.seen,
            [
                ("Target.getTargets", None),
                ("Target.attachToTarget", None),
                ("Page.enable", "S1"),
                ("Motion.createPointer", "S1"),
                ("Motion.glideTo", "S1"),
                ("Motion.tap", "S1"),
                ("Motion.enterText", "S1"),
                ("Motion.wheel", "S1"),
                ("Page.navigate", "S1"),
                ("Browser.close", None),
            ],
        )

    async def test_motion_from_cdp_supports_async_cdp_session(self):
        import asyncio

        calls = []
        detached = []

        class AsyncSession:
            async def send(self, method, params=None):
                calls.append((method, params))
                if method == "Page.getLayoutMetrics":
                    return {"cssVisualViewport": {"clientWidth": 1000, "clientHeight": 800}}
                return {"durationMs": 17.5}

            async def detach(self):
                detached.append(True)

        motion = Motion.from_cdp(AsyncSession())
        self.assertIsNone(motion.pointer_pos)
        # Concurrent glide_to calls trigger exactly one off-target createPointer.
        d1, d2 = await asyncio.gather(
            motion.glide_to(120, 96),
            motion.glide_to(300, 220),
        )
        self.assertEqual((d1, d2), (17.5, 17.5))
        self.assertEqual(motion.pointer_pos, (300.0, 220.0))
        self.assertEqual(await motion.drag_to(410, 260), 17.5)
        self.assertEqual(motion.pointer_pos, (410.0, 260.0))
        # ensure_pointer reuses existing pointer without sending another createPointer.
        self.assertEqual(await motion.ensure_pointer((10, 10)), (410.0, 260.0))
        await motion.destroy_pointer()
        self.assertIsNone(motion.pointer_pos)
        await motion.detach()

        creates = [p for m, p in calls if m == "Motion.createPointer"]
        self.assertEqual(creates, [{"x": 850.0, "y": 680.0}])
        self.assertEqual(detached, [True])

    async def test_motion_ensure_pointer_with_stealth_cdp_reuses_and_resets(self):
        srv = _MockCdpServer("/devtools/page/ensure-ptr")
        try:
            with StealthCdp.connect(srv.url) as cdp:
                motion = Motion.from_cdp(cdp)
                self.assertIsNone(motion.pointer_pos)
                pos = await motion.ensure_pointer()
                # Mock server returns {} for Page.getLayoutMetrics -> 1280x800 fallback -> (153.6, 96.0).
                self.assertEqual(pos, (1280.0 * 0.12, 800.0 * 0.12))
                self.assertEqual(motion.pointer_pos, pos)
                await motion.glide_to(500, 300)
                self.assertEqual(motion.pointer_pos, (500.0, 300.0))
                await motion.destroy_pointer()
                self.assertIsNone(motion.pointer_pos)
        finally:
            srv.join()

        methods = [m for m, _ in srv.seen]
        self.assertEqual(methods.count("Motion.createPointer"), 1)
        self.assertEqual(methods, [
            "Page.enable",
            "Page.getLayoutMetrics",
            "Motion.createPointer",
            "Motion.glideTo",
            "Motion.destroyPointer",
            "Browser.close",
        ])

    def test_shardx_import_succeeds_without_patchright(self):
        pkg_root = Path(__file__).resolve().parents[1] / "shardx"
        ns = "shardx_nopatchright_test"
        saved = {k: v for k, v in sys.modules.items() if k == "patchright" or k.startswith("patchright.") or k == ns or k.startswith(ns + ".")}
        try:
            for k in list(saved):
                sys.modules.pop(k, None)
            sys.modules["patchright"] = None
            sys.modules["patchright.async_api"] = None

            pkg = types.ModuleType(ns)
            pkg.__path__ = [str(pkg_root)]
            sys.modules[ns] = pkg
            if "httpx" not in sys.modules:
                sys.modules["httpx"] = types.ModuleType("httpx")

            init_spec = importlib.util.spec_from_file_location(f"{ns}.__init__", pkg_root / "__init__.py")
            sdk_mod = importlib.util.module_from_spec(init_spec)
            sys.modules[init_spec.name] = sdk_mod
            init_spec.loader.exec_module(sdk_mod)

            self.assertTrue(hasattr(sdk_mod, "StealthCdp"))
            self.assertTrue(hasattr(sdk_mod, "Motion"))
            self.assertTrue(hasattr(sdk_mod.Motion, "from_cdp"))

            # ShardX.session() raises clear ImportError and still cleans up BrowserSession when patchright is absent.
            import asyncio
            import tempfile

            with tempfile.TemporaryDirectory() as tmp:
                sdk = sdk_mod.ShardX(cache_dir=tmp, profiles_dir=tmp)
                stopped = []

                class FakeProc:
                    def poll(self):
                        return None

                class FakeSess:
                    cdp_url = "ws://127.0.0.1:9222/devtools/browser/fake"
                    process = FakeProc()

                    def stop(self):
                        stopped.append(True)

                sdk.launch = lambda *a, **kw: FakeSess()

                async def run_session():
                    async with sdk.session({}):
                        pass

                with self.assertRaisesRegex(ImportError, r"StealthCdp"):
                    asyncio.run(run_session())
                self.assertEqual(stopped, [True])

                # Missing cdp_url with exited engine surfaces exit code and calls stop().
                stopped.clear()

                class DeadProc:
                    def poll(self):
                        return 42

                class DeadSess:
                    cdp_url = None
                    process = DeadProc()

                    def stop(self):
                        stopped.append(True)

                sdk.launch = lambda *a, **kw: DeadSess()
                with self.assertRaisesRegex(RuntimeError, r"code 42"):
                    asyncio.run(run_session())
                self.assertEqual(stopped, [True])
        finally:
            for k in list(sys.modules):
                if k == ns or k.startswith(ns + "."):
                    sys.modules.pop(k, None)
            sys.modules.pop("patchright", None)
            sys.modules.pop("patchright.async_api", None)
            sys.modules.update(saved)

    def test_browser_session_cleanup_and_launch_error_messages(self):
        import tempfile
        import time

        browser_path = Path(__file__).resolve().parents[1] / "shardx" / "browser.py"
        pkg_root = Path(__file__).resolve().parents[1] / "shardx"
        ns = "shardx_browser_cleanup_test"
        pkg = types.ModuleType(ns)
        pkg.__path__ = [str(pkg_root)]
        sys.modules[ns] = pkg
        if "httpx" not in sys.modules:
            sys.modules["httpx"] = types.ModuleType("httpx")
        try:
            for m in ("host", "languages", "proxy_tls", "engine_caps", "proxy", "geo",
                      "auto_resolve", "randomize", "runtime", "profile", "sanitize", "screen", "widevine"):
                sp = importlib.util.spec_from_file_location(f"{ns}.{m}", pkg_root / f"{m}.py")
                mm = importlib.util.module_from_spec(sp)
                sys.modules[sp.name] = mm
                sp.loader.exec_module(mm)
            bspec = importlib.util.spec_from_file_location(f"{ns}.browser", browser_path)
            bmod = importlib.util.module_from_spec(bspec)
            sys.modules[bspec.name] = bmod
            bspec.loader.exec_module(bmod)

            with tempfile.TemporaryDirectory() as tmp:
                udd = Path(tmp) / "udd"
                udd.mkdir()

                class DeadProc:
                    pid = 99999

                    def poll(self):
                        return 1

                t0 = time.monotonic()
                ep = bmod._read_cdp_endpoint(udd, timeout=10.0, proc=DeadProc())
                self.assertIsNone(ep)
                self.assertLess(time.monotonic() - t0, 1.0, "_read_cdp_endpoint must bail immediately when process exits")

                class ErrorProc:
                    def poll(self):
                        return None

                    def terminate(self):
                        raise PermissionError("access denied")

                    def send_signal(self, sig):
                        raise PermissionError("access denied")

                sess = bmod.BrowserSession(pid=1, user_data_dir=udd, cdp_url=None, process=ErrorProc())
                sess.stop(timeout=0.1)  # must not raise on OSError/PermissionError
                self.assertTrue(sess._stopped)

                # Browser.launch wraps OSError from Popen with binary path context.
                rt_mod = sys.modules[f"{ns}.runtime"]
                prof_mod = sys.modules[f"{ns}.profile"]
                rt = rt_mod.Runtime(cache_dir=Path(tmp) / "cache", profiles_dir=Path(tmp) / "profiles")
                rt.install = lambda force=False: None
                b = bmod.Browser(rt)
                orig_popen = bmod.subprocess.Popen
                bmod.subprocess.Popen = lambda *a, **kw: (_ for _ in ()).throw(FileNotFoundError("no such file"))
                try:
                    p = prof_mod.Profile({"navigator": {"platform": "Windows", "language": "en-US"}}, id="p-err")
                    with self.assertRaisesRegex(RuntimeError, r"Failed to launch ShardX browser binary"):
                        b.launch(p)
                finally:
                    bmod.subprocess.Popen = orig_popen
        finally:
            for k in list(sys.modules):
                if k == ns or k.startswith(ns + "."):
                    sys.modules.pop(k, None)


if __name__ == "__main__":
    unittest.main()
