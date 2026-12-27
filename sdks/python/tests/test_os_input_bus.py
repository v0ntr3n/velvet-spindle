"""Unit tests for Python SDK OsInputClient (Launcher Zero-CDP HTTP API),
BusClient (NDJSON-over-TCP Control Bus v2), and zero_cdp launch args.

Compatible with both `pytest` and `python -m unittest discover`.
"""
from __future__ import annotations

import asyncio
import concurrent.futures
import http.server
import json
import socket
import sys
import threading
import time
import unittest
from pathlib import Path

SDK_ROOT = Path(__file__).resolve().parents[1]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from shardx import (
    BUS_CAPABILITY_RPC_V2,
    BUS_PROTOCOL_VERSION,
    BusClient,
    BusRpcError,
    OsInputClient,
    OsInputError,
    Profile,
    ShardX,
    WindowBox,
    build_launch_args,
    hello_supports_rpc,
    is_bus_action_packet,
    is_v2_rpc_packet,
    normalize_rpc_id,
)


class _MockLauncherServer:
    def __init__(self) -> None:
        self.seen: list[dict] = []
        seen_ref = self.seen
        hang_ev = threading.Event()
        self._hang_ev = hang_ev

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format, *args):  # noqa: A002
                pass

            def _read_json(self):
                length = int(self.headers.get("Content-Length", "0"))
                if length <= 0:
                    return None
                raw = self.rfile.read(length).decode("utf-8")
                return json.loads(raw) if raw else None

            def _send_json(self, status: int, payload: dict) -> None:
                data = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                seen_ref.append({
                    "method": "GET",
                    "path": self.path,
                    "auth": self.headers.get("Authorization"),
                    "body": None,
                })
                if self.path == "/profiles/hang-prof/control":
                    hang_ev.wait(timeout=3.0)
                    return
                if self.path == "/profiles/prof%201/control":
                    self._send_json(200, {
                        "profile_id": "prof 1",
                        "running": True,
                        "pid": 7777,
                        "cdp_enabled": False,
                        "cdp_ws_url": None,
                        "bus_connected": True,
                        "bus_rpc_v2": True,
                        "os_input_available": True,
                        "os_input_backend": "win32",
                        "recommended_mode": "os_input",
                    })
                    return
                self._send_json(404, {"error": "not found"})

            def do_POST(self):
                body = self._read_json()
                seen_ref.append({
                    "method": "POST",
                    "path": self.path,
                    "auth": self.headers.get("Authorization"),
                    "body": body,
                })
                if self.path.startswith("/profiles/prof%201/input/"):
                    op = self.path.rsplit("/", 1)[-1]
                    self._send_json(200, {"ok": True, "op": op, "duration_ms": 38})
                    return
                if self.path == "/profiles/prof%201/bus/rpc":
                    if body and body.get("method") == "fail.v1":
                        self._send_json(409, {
                            "ok": False,
                            "error": {
                                "code": "BUS_RPC_UNSUPPORTED",
                                "message": "browser is v1 or disconnected",
                            },
                        })
                        return
                    self._send_json(200, {
                        "ok": True,
                        "result": {
                            "echoed": body.get("method"),
                            "params": body.get("params", {}),
                            "tab_id": body.get("tab_id"),
                        },
                    })
                    return
                self._send_json(404, {"error": "not found"})

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def close(self) -> None:
        self._hang_ev.set()
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)


class _MockBusV2Server:
    def __init__(self) -> None:
        self.received_hello: dict | None = None
        self._srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._srv.bind(("127.0.0.1", 0))
        self._srv.listen(4)
        self.port = self._srv.getsockname()[1]
        self._stop = threading.Event()
        self._conns: list[socket.socket] = []
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def _accept_loop(self) -> None:
        self._srv.settimeout(0.2)
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            self._conns.append(conn)
            threading.Thread(target=self._handle_conn, args=(conn,), daemon=True).start()

    def _handle_conn(self, conn: socket.socket) -> None:
        write_lock = threading.Lock()

        def send_obj(obj: dict) -> None:
            raw = (json.dumps(obj) + "\n").encode("utf-8")
            try:
                with write_lock:
                    conn.sendall(raw)
            except OSError:
                pass

        buf = bytearray()
        with conn:
            while not self._stop.is_set():
                try:
                    chunk = conn.recv(4096)
                except OSError:
                    return
                if not chunk:
                    return
                buf.extend(chunk)
                while b"\n" in buf:
                    nl = buf.index(b"\n")
                    line = bytes(buf[:nl]).decode("utf-8").strip()
                    del buf[: nl + 1]
                    if not line:
                        continue
                    msg = json.loads(line)
                    if "hello" in msg:
                        self.received_hello = msg
                        # Send peer Hello + v1 action + malformed JSON line
                        with write_lock:
                            conn.sendall(
                                (
                                    json.dumps({"hello": "broker", "protocol_version": 2, "capabilities": ["rpc-v2"]})
                                    + "\n"
                                    + json.dumps({"t": "mouse", "x": 1, "y": 2})
                                    + "\n{broken-json\n"
                                ).encode("utf-8")
                            )
                        continue

                    method = msg.get("method")
                    req_id = msg.get("id")
                    if method == "slow.one":
                        def delayed_reply(rid=req_id):
                            time.sleep(0.06)
                            send_obj({"v": 2, "id": int(rid), "ok": True, "result": {"seq": "slow"}})
                        threading.Thread(target=delayed_reply, daemon=True).start()
                    elif method == "fast.two":
                        send_obj({"id": str(req_id), "ok": True, "result": {"seq": "fast", "tab": msg.get("tab_id")}})
                    elif method == "err.tab":
                        send_obj({"id": req_id, "ok": False, "error": {"code": "NO_SUCH_TAB", "message": "gone"}})
                    elif method == "err.num":
                        send_obj({"id": req_id, "ok": False, "error": {"code": 502, "message": "upstream"}})
                    elif method == "never.reply":
                        pass
                    elif method == "drop.eof":
                        return
                    elif method == "page.info":
                        send_obj({"id": req_id, "ok": True, "result": {"url": "http://127.0.0.1/", "title": "Py"}})

    def close(self) -> None:
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        for c in self._conns:
            try:
                c.close()
            except OSError:
                pass
        self._thread.join(timeout=2.0)


class OsInputAndBusTests(unittest.TestCase):
    def test_os_input_client_endpoints_auth_and_errors(self) -> None:
        srv = _MockLauncherServer()
        self.addCleanup(srv.close)

        client = OsInputClient(srv.base_url + "/", token="py-secret", timeout=3.0)

        status = client.control_status("prof 1")
        self.assertEqual(status.profile_id, "prof 1")
        self.assertTrue(status.running)
        self.assertEqual(status.pid, 7777)
        self.assertFalse(status.cdp_enabled)
        self.assertTrue(status.bus_rpc_v2)
        self.assertEqual(status.os_input_backend, "win32")
        self.assertEqual(srv.seen[-1]["auth"], "Bearer py-secret")

        client.move("prof 1", 100, 200, target_width=64, viewport_offset_x=8, viewport_offset_y=88, dpr=1.25)
        self.assertEqual(srv.seen[-1]["path"], "/profiles/prof%201/input/move")
        self.assertEqual(srv.seen[-1]["body"], {
            "x": 100.0,
            "y": 200.0,
            "target_width": 64.0,
            "viewport_offset_x": 8.0,
            "viewport_offset_y": 88.0,
            "dpr": 1.25,
        })

        client.click("prof 1", 120, 220, button="right", click_count=2, target_width=40)
        self.assertEqual(srv.seen[-1]["path"], "/profiles/prof%201/input/click")
        self.assertEqual(srv.seen[-1]["body"], {
            "x": 120.0,
            "y": 220.0,
            "button": "right",
            "click_count": 2,
            "target_width": 40.0,
        })

        client.drag("prof 1", 10, 20, 300, 400, button="left", dpr=2.0)
        self.assertEqual(srv.seen[-1]["path"], "/profiles/prof%201/input/drag")
        self.assertEqual(srv.seen[-1]["body"], {
            "from_x": 10.0,
            "from_y": 20.0,
            "to_x": 300.0,
            "to_y": 400.0,
            "button": "left",
            "dpr": 2.0,
        })

        client.type_text("prof 1", "hello python")
        self.assertEqual(srv.seen[-1]["path"], "/profiles/prof%201/input/type")
        self.assertEqual(srv.seen[-1]["body"], {"text": "hello python"})

        client.key("prof 1", "Enter", modifiers=["Control", "Shift"])
        self.assertEqual(srv.seen[-1]["path"], "/profiles/prof%201/input/key")
        self.assertEqual(srv.seen[-1]["body"], {"key": "Enter", "modifiers": ["Control", "Shift"]})

        client.scroll("prof 1", 250, 300, 0, -120, viewport_offset_y=80, dpr=1.0)
        self.assertEqual(srv.seen[-1]["path"], "/profiles/prof%201/input/scroll")
        self.assertEqual(srv.seen[-1]["body"], {
            "x": 250.0,
            "y": 300.0,
            "dx": 0.0,
            "dy": -120.0,
            "viewport_offset_y": 80.0,
            "dpr": 1.0,
        })

        rpc_res = client.bus_rpc("prof 1", "dom.bounds", {"selector": "#go"}, tab_id="tab-3", timeout_ms=4000)
        self.assertEqual(rpc_res, {"echoed": "dom.bounds", "params": {"selector": "#go"}, "tab_id": "tab-3"})
        self.assertEqual(srv.seen[-1]["body"], {
            "method": "dom.bounds",
            "params": {"selector": "#go"},
            "tab_id": "tab-3",
            "timeout_ms": 4000,
        })

        with self.assertRaises(OsInputError) as cm:
            client.bus_rpc("prof 1", "fail.v1")
        self.assertEqual(cm.exception.status, 409)
        self.assertEqual(cm.exception.code, "BUS_RPC_UNSUPPORTED")
        self.assertIn("BUS_RPC_UNSUPPORTED: browser is v1 or disconnected", str(cm.exception))

        # Timeout check
        fast = OsInputClient(srv.base_url, timeout=0.08)
        with self.assertRaises(OsInputError) as tcm:
            fast.control_status("hang-prof")
        self.assertEqual(tcm.exception.code, "TIMEOUT")

        # Validation checks (including rejecting bool as coordinate)
        with self.assertRaises(ValueError):
            client.move("prof 1", float("nan"), 10)
        with self.assertRaises(ValueError):
            client.move("prof 1", True, 10)  # type: ignore[arg-type]
        with self.assertRaises(ValueError):
            client.type_text("prof 1", "")
        with self.assertRaises(ValueError):
            client.key("prof 1", "   ")
        with self.assertRaises(ValueError):
            client.bus_rpc("prof 1", "")

    def test_bus_client_hello_concurrent_rpc_errors_timeout_and_eof(self) -> None:
        self.assertEqual(BUS_PROTOCOL_VERSION, 2)
        self.assertEqual(BUS_CAPABILITY_RPC_V2, "rpc-v2")
        self.assertEqual(normalize_rpc_id("12"), "12")
        self.assertEqual(normalize_rpc_id(12), "12")
        self.assertIsNone(normalize_rpc_id(True))
        self.assertIsNone(normalize_rpc_id(""))
        self.assertTrue(is_v2_rpc_packet({"id": "1", "method": "page.info"}))
        self.assertTrue(is_v2_rpc_packet({"v": 2, "t": "mouse"}))
        self.assertFalse(is_v2_rpc_packet({"t": "mouse"}))
        self.assertTrue(is_bus_action_packet({"t": "mouse"}))
        self.assertFalse(is_bus_action_packet({"id": "1", "ok": True, "t": "spoof"}))
        self.assertTrue(hello_supports_rpc({"protocol_version": 2}))
        self.assertTrue(hello_supports_rpc({"capabilities": ["rpc-v2"]}))
        self.assertFalse(hello_supports_rpc({"protocol_version": 1, "capabilities": []}))

        srv = _MockBusV2Server()
        self.addCleanup(srv.close)

        with BusClient.connect(
            srv.port,
            token="bus-tok",
            group="grp-1",
            profile="p-bus",
            win=WindowBox(w=1280, h=800, max_w=1920, max_h=1080, fixed=False),
            timeout=2.0,
        ) as bus:
            # Concurrent out-of-order RPCs from multiple threads
            with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
                f_slow = pool.submit(bus.rpc, "slow.one", {"a": 1})
                f_fast = pool.submit(bus.rpc, "fast.two", {"b": 2}, tab_id="tab-5")
                f_info = pool.submit(bus.page_info)
                self.assertEqual(f_slow.result(timeout=2.0), {"seq": "slow"})
                self.assertEqual(f_fast.result(timeout=2.0), {"seq": "fast", "tab": "tab-5"})
                self.assertEqual(f_info.result(timeout=2.0), {"url": "http://127.0.0.1/", "title": "Py"})

            self.assertEqual(bus.pending_count, 0)
            self.assertIsNotNone(srv.received_hello)
            self.assertEqual(srv.received_hello["hello"], "grp-1")
            self.assertEqual(srv.received_hello["token"], "bus-tok")
            self.assertEqual(srv.received_hello["profile"], "p-bus")
            self.assertEqual(srv.received_hello["protocol_version"], 2)
            self.assertEqual(srv.received_hello["capabilities"], ["rpc-v2"])
            self.assertTrue(hello_supports_rpc(bus.peer_hello))

            # Structured RPC errors (string and numeric code)
            with self.assertRaises(BusRpcError) as e1:
                bus.rpc("err.tab")
            self.assertEqual(e1.exception.code, "NO_SUCH_TAB")
            with self.assertRaises(BusRpcError) as e2:
                bus.rpc("err.num")
            self.assertEqual(e2.exception.code, "502")

            # Per-call timeout removes waiter (zero leak)
            with self.assertRaises(BusRpcError) as te:
                bus.rpc("never.reply", timeout=0.08)
            self.assertEqual(te.exception.code, "TIMEOUT")
            self.assertEqual(bus.pending_count, 0)

            # Sudden EOF fails all in-flight RPCs with DISCONNECTED
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                f_hang = pool.submit(bus.rpc, "never.reply", timeout=5.0)
                time.sleep(0.03)
                f_drop = pool.submit(bus.rpc, "drop.eof", timeout=5.0)
                for fut in (f_hang, f_drop):
                    with self.assertRaises(BusRpcError) as de:
                        fut.result(timeout=2.0)
                    self.assertEqual(de.exception.code, "DISCONNECTED")

            self.assertTrue(bus.closed)
            self.assertEqual(bus.pending_count, 0)
            with self.assertRaises(BusRpcError) as ce:
                bus.page_info()
            self.assertEqual(ce.exception.code, "DISCONNECTED")

    def test_zero_cdp_launch_args_and_session_guard(self) -> None:
        profile = Profile(
            {
                "navigator": {"platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"},
                "screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1032, "device_pixel_ratio": 1},
                "webgpu": {"vendor": "nvidia", "limits": {"maxBufferSize": 1024}},
            },
            id="p-zero-py",
        )

        zero_args = build_launch_args(
            binary_path="/usr/bin/chrome",
            profile=profile,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            cdp=True,
            zero_cdp=True,
            bus_port=45123,
            bus_token="tok-v2",
            sync_profile="sync-py",
        )
        self.assertNotIn("--remote-debugging-port=0", zero_args)
        self.assertNotIn("--shardx-automation", zero_args)
        self.assertIn("--hide-crash-restore-bubble", zero_args)
        self.assertIn("--shardx-bus=127.0.0.1:45123", zero_args)
        self.assertIn("--shardx-bus-token=tok-v2", zero_args)
        self.assertIn("--shardx-sync-profile=sync-py", zero_args)

        cdp_args = build_launch_args(
            binary_path="/usr/bin/chrome",
            profile=profile,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            cdp=True,
            zero_cdp=False,
            bus_port=45123,
            bus_token="tok-v2",
        )
        self.assertIn("--remote-debugging-port=0", cdp_args)
        self.assertIn("--shardx-automation", cdp_args)
        self.assertIn("--shardx-bus=127.0.0.1:45123", cdp_args)

        sdk = ShardX()

        async def _try_session():
            async with sdk.session(profile, zero_cdp=True):
                pass

        with self.assertRaises(ValueError):
            asyncio.run(_try_session())


if __name__ == "__main__":
    unittest.main()
