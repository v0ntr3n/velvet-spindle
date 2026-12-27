// Unit tests for Node SDK OsInputClient (Launcher Zero-CDP HTTP API),
// BusClient (NDJSON-over-TCP Control Bus v2), and zeroCdp launch args.
import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { createServer as createTcpServer } from "node:net";

import {
  BUS_CAPABILITY_RPC_V2,
  BUS_PROTOCOL_VERSION,
  BusClient,
  BusRpcError,
  OsInputClient,
  OsInputError,
  Profile,
  ShardX,
  buildLaunchArgs,
  helloSupportsRpc,
  isBusActionPacket,
  isV2RpcPacket,
  normalizeRpcId,
} from "../dist/index.js";

test("OsInputClient exercises controlStatus, input/*, busRpc, Bearer auth, encoding, and error handling", async (t) => {
  const seen = [];
  const sockets = new Set();
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8");
      const body = raw ? JSON.parse(raw) : null;
      seen.push({
        method: req.method,
        url: req.url,
        auth: req.headers.authorization || null,
        body,
      });

      if (req.url === "/profiles/hang-prof/control") {
        return; // deliberately hang for timeout test
      }
      if (req.method === "GET" && req.url === "/profiles/prof%201/control") {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            profile_id: "prof 1",
            running: true,
            pid: 9001,
            cdp_enabled: false,
            cdp_ws_url: null,
            bus_connected: true,
            bus_rpc_v2: true,
            os_input_available: true,
            os_input_backend: "win32",
            recommended_mode: "os_input",
          }),
        );
        return;
      }
      if (req.method === "POST" && req.url.startsWith("/profiles/prof%201/input/")) {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ ok: true, op: req.url.split("/").pop(), duration_ms: 42 }));
        return;
      }
      if (req.method === "POST" && req.url === "/profiles/prof%201/bus/rpc") {
        if (body?.method === "fail.v1") {
          res.writeHead(409, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              ok: false,
              error: { code: "BUS_RPC_UNSUPPORTED", message: "v1 engine connected" },
            }),
          );
          return;
        }
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            ok: true,
            result: { echoed: body.method, params: body.params ?? {}, tab_id: body.tab_id ?? null },
          }),
        );
        return;
      }
      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "profile not found" }));
    });
  });
  server.on("connection", (s) => {
    sockets.add(s);
    s.on("close", () => sockets.delete(s));
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(async () => {
    for (const s of sockets) s.destroy();
    await new Promise((resolve) => server.close(resolve));
  });

  const { port } = server.address();
  const client = new OsInputClient({
    baseUrl: `http://127.0.0.1:${port}/`,
    token: "secret-bearer",
    timeoutMs: 3000,
  });

  const status = await client.controlStatus("prof 1");
  assert.equal(status.profile_id, "prof 1");
  assert.equal(status.running, true);
  assert.equal(status.pid, 9001);
  assert.equal(status.cdp_enabled, false);
  assert.equal(status.bus_rpc_v2, true);
  assert.equal(status.os_input_backend, "win32");
  assert.equal(seen.at(-1).auth, "Bearer secret-bearer");

  await client.move("prof 1", 100, 200, {
    targetWidth: 64,
    viewportOffsetX: 8,
    viewportOffsetY: 88,
    dpr: 1.25,
  });
  assert.equal(seen.at(-1).url, "/profiles/prof%201/input/move");
  assert.deepEqual(seen.at(-1).body, {
    x: 100,
    y: 200,
    target_width: 64,
    viewport_offset_x: 8,
    viewport_offset_y: 88,
    dpr: 1.25,
  });

  await client.click("prof 1", 100, 200, { button: "right", clickCount: 2, targetWidth: 40 });
  assert.equal(seen.at(-1).url, "/profiles/prof%201/input/click");
  assert.deepEqual(seen.at(-1).body, {
    x: 100,
    y: 200,
    button: "right",
    click_count: 2,
    target_width: 40,
  });

  await client.drag("prof 1", 10, 20, 300, 400, { button: "left", dpr: 2 });
  assert.equal(seen.at(-1).url, "/profiles/prof%201/input/drag");
  assert.deepEqual(seen.at(-1).body, {
    from_x: 10,
    from_y: 20,
    to_x: 300,
    to_y: 400,
    button: "left",
    dpr: 2,
  });

  await client.type("prof 1", "hello os input");
  assert.equal(seen.at(-1).url, "/profiles/prof%201/input/type");
  assert.deepEqual(seen.at(-1).body, { text: "hello os input" });

  await client.key("prof 1", "a", { modifiers: ["Control"] });
  assert.equal(seen.at(-1).url, "/profiles/prof%201/input/key");
  assert.deepEqual(seen.at(-1).body, { key: "a", modifiers: ["Control"] });

  await client.scroll("prof 1", 250, 300, 0, -120, { viewportOffsetY: 80, dpr: 1 });
  assert.equal(seen.at(-1).url, "/profiles/prof%201/input/scroll");
  assert.deepEqual(seen.at(-1).body, {
    x: 250,
    y: 300,
    dx: 0,
    dy: -120,
    viewport_offset_y: 80,
    dpr: 1,
  });

  const rpcRes = await client.busRpc("prof 1", "dom.bounds", { selector: "#go" }, {
    tabId: "tab-7",
    timeoutMs: 4000,
  });
  assert.deepEqual(rpcRes, {
    echoed: "dom.bounds",
    params: { selector: "#go" },
    tab_id: "tab-7",
  });
  assert.deepEqual(seen.at(-1).body, {
    method: "dom.bounds",
    params: { selector: "#go" },
    tab_id: "tab-7",
    timeout_ms: 4000,
  });

  await assert.rejects(
    () => client.busRpc("prof 1", "fail.v1"),
    (err) => {
      assert.ok(err instanceof OsInputError);
      assert.equal(err.status, 409);
      assert.equal(err.code, "BUS_RPC_UNSUPPORTED");
      assert.match(err.message, /BUS_RPC_UNSUPPORTED: v1 engine connected/);
      return true;
    },
  );

  // Timeout check
  const fastClient = new OsInputClient({ baseUrl: `http://127.0.0.1:${port}`, timeoutMs: 80 });
  await assert.rejects(
    () => fastClient.controlStatus("hang-prof"),
    (err) => err instanceof OsInputError && err.code === "TIMEOUT",
  );

  // Validation checks
  await assert.rejects(() => client.move("prof 1", Number.NaN, 10), RangeError);
  await assert.rejects(() => client.type("prof 1", ""), TypeError);
  await assert.rejects(() => client.key("prof 1", "   "), TypeError);
  await assert.rejects(() => client.busRpc("prof 1", ""), TypeError);
});

test("BusClient supports Hello handshake, concurrent out-of-order RPCs, v1 isolation, errors, timeout, and EOF cleanup", async (t) => {
  // Protocol helpers
  assert.equal(BUS_PROTOCOL_VERSION, 2);
  assert.equal(BUS_CAPABILITY_RPC_V2, "rpc-v2");
  assert.equal(normalizeRpcId("42"), "42");
  assert.equal(normalizeRpcId(42), "42");
  assert.equal(normalizeRpcId(""), null);
  assert.equal(normalizeRpcId(null), null);
  assert.equal(isV2RpcPacket({ id: "1", method: "page.info" }), true);
  assert.equal(isV2RpcPacket({ v: 2, t: "mouse" }), true);
  assert.equal(isV2RpcPacket({ t: "mouse", x: 1, y: 2 }), false);
  assert.equal(isBusActionPacket({ t: "mouse", x: 1, y: 2 }), true);
  assert.equal(isBusActionPacket({ id: "1", ok: true, t: "spoof" }), false);
  assert.equal(helloSupportsRpc({ protocol_version: 2 }), true);
  assert.equal(helloSupportsRpc({ capabilities: ["rpc-v2"] }), true);
  assert.equal(helloSupportsRpc({ protocol_version: 1, capabilities: [] }), false);

  let receivedHello = null;
  const serverSockets = new Set();
  const tcpServer = createTcpServer((sock) => {
    serverSockets.add(sock);
    sock.on("close", () => serverSockets.delete(sock));
    let buf = "";
    sock.on("data", (chunk) => {
      buf += chunk.toString("utf8");
      let nl = buf.indexOf("\n");
      while (nl !== -1) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (!line) {
          nl = buf.indexOf("\n");
          continue;
        }
        const msg = JSON.parse(line);
        if (msg.hello !== undefined) {
          receivedHello = msg;
          // Send peer Hello + interleaved v1 action + malformed line to verify resilience
          sock.write(
            JSON.stringify({ hello: "broker", protocol_version: 2, capabilities: ["rpc-v2"] }) +
              "\n" +
              JSON.stringify({ t: "mouse", x: 10, y: 20 }) +
              "\n" +
              "{not-json\n",
          );
          nl = buf.indexOf("\n");
          continue;
        }

        if (msg.method === "slow.one") {
          setTimeout(() => {
            if (!sock.destroyed) {
              // Reply with integer id + optional v: 2
              sock.write(JSON.stringify({ v: 2, id: Number(msg.id), ok: true, result: { order: "first-sent-second-done" } }) + "\n");
            }
          }, 50);
        } else if (msg.method === "fast.two") {
          // Reply immediately with string id (out-of-order ahead of slow.one)
          sock.write(JSON.stringify({ id: String(msg.id), ok: true, result: { order: "second-sent-first-done", tab: msg.tab_id } }) + "\n");
        } else if (msg.method === "err.tab") {
          sock.write(
            JSON.stringify({
              id: msg.id,
              ok: false,
              error: { code: "NO_SUCH_TAB", message: "tab-missing gone" },
            }) + "\n",
          );
        } else if (msg.method === "err.num") {
          sock.write(
            JSON.stringify({
              id: msg.id,
              ok: false,
              error: { code: 404, message: "numeric code" },
            }) + "\n",
          );
        } else if (msg.method === "never.reply") {
          // Intentionally never reply (timeout test)
        } else if (msg.method === "drop.eof") {
          sock.destroy();
        } else if (msg.method === "page.info") {
          sock.write(JSON.stringify({ id: msg.id, ok: true, result: { url: "http://127.0.0.1/", title: "Home" } }) + "\n");
        }
        nl = buf.indexOf("\n");
      }
    });
  });

  await new Promise((resolve) => tcpServer.listen(0, "127.0.0.1", resolve));
  t.after(async () => {
    for (const s of serverSockets) s.destroy();
    await new Promise((resolve) => tcpServer.close(resolve));
  });
  const { port } = tcpServer.address();

  const bus = await BusClient.connect({
    port,
    token: "bus-secret",
    group: "sync-a",
    profile: "p-bus-1",
    timeoutMs: 2000,
  });

  // 1. Concurrent out-of-order correlated RPCs
  const [res1, res2, info] = await Promise.all([
    bus.rpc("slow.one", { a: 1 }),
    bus.rpc("fast.two", { b: 2 }, { tabId: "tab-9" }),
    bus.pageInfo(),
  ]);
  assert.deepEqual(res1, { order: "first-sent-second-done" });
  assert.deepEqual(res2, { order: "second-sent-first-done", tab: "tab-9" });
  assert.deepEqual(info, { url: "http://127.0.0.1/", title: "Home" });
  assert.equal(bus.pendingCount, 0);

  // Verify Hello handshake received by server
  assert.equal(receivedHello.hello, "sync-a");
  assert.equal(receivedHello.token, "bus-secret");
  assert.equal(receivedHello.profile, "p-bus-1");
  assert.equal(receivedHello.protocol_version, 2);
  assert.deepEqual(receivedHello.capabilities, ["rpc-v2"]);
  assert.equal(helloSupportsRpc(bus.peerHello), true);

  // 2. Structured RPC errors (string and numeric error codes)
  await assert.rejects(
    () => bus.rpc("err.tab"),
    (err) => err instanceof BusRpcError && err.code === "NO_SUCH_TAB" && /tab-missing gone/.test(err.message),
  );
  await assert.rejects(
    () => bus.rpc("err.num"),
    (err) => err instanceof BusRpcError && err.code === "404" && /numeric code/.test(err.message),
  );

  // 3. Per-RPC timeout removes pending waiter (zero leak)
  await assert.rejects(
    () => bus.rpc("never.reply", {}, { timeoutMs: 80 }),
    (err) => err instanceof BusRpcError && err.code === "TIMEOUT",
  );
  assert.equal(bus.pendingCount, 0);

  // 4. EOF immediately fails all in-flight RPCs with DISCONNECTED and marks client closed
  const inflightHang = bus.rpc("never.reply", {}, { timeoutMs: 5000 });
  const triggerDrop = bus.rpc("drop.eof", {}, { timeoutMs: 5000 });
  const settled = await Promise.allSettled([inflightHang, triggerDrop]);
  for (const s of settled) {
    assert.equal(s.status, "rejected");
    assert.ok(s.reason instanceof BusRpcError);
    assert.equal(s.reason.code, "DISCONNECTED");
  }
  assert.equal(bus.closed, true);
  assert.equal(bus.pendingCount, 0);

  // Subsequent RPC on closed client fails immediately
  await assert.rejects(
    () => bus.rpc("page.info"),
    (err) => err instanceof BusRpcError && err.code === "DISCONNECTED",
  );
  await bus.close();
});

test("zeroCdp omits CDP flags while preserving Control Bus flags, and ShardX.session rejects zeroCdp", async () => {
  const profile = new Profile(
    {
      navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
      screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1032, device_pixel_ratio: 1 },
      webgpu: { vendor: "nvidia", limits: { maxBufferSize: 1024 } },
    },
    "p-zero-1",
  );

  const zeroArgs = buildLaunchArgs({
    profile,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: {
      cdp: true,
      zeroCdp: true,
      busPort: 45123,
      busToken: "tok-v2",
      syncProfile: "sync-p1",
    },
    useRealScreen: false,
    useRealGpu: false,
    webrtcMode: "auto",
  });
  assert.equal(zeroArgs.includes("--remote-debugging-port=0"), false);
  assert.equal(zeroArgs.includes("--shardx-automation"), false);
  assert.equal(zeroArgs.includes("--hide-crash-restore-bubble"), true);
  assert.equal(zeroArgs.includes("--shardx-bus=127.0.0.1:45123"), true);
  assert.equal(zeroArgs.includes("--shardx-bus-token=tok-v2"), true);
  assert.equal(zeroArgs.includes("--shardx-sync-profile=sync-p1"), true);

  const normalCdpArgs = buildLaunchArgs({
    profile,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: {
      cdp: true,
      zeroCdp: false,
      busPort: 45123,
      busToken: "tok-v2",
    },
    useRealScreen: false,
    useRealGpu: false,
    webrtcMode: "auto",
  });
  assert.equal(normalCdpArgs.includes("--remote-debugging-port=0"), true);
  assert.equal(normalCdpArgs.includes("--shardx-automation"), true);
  assert.equal(normalCdpArgs.includes("--shardx-bus=127.0.0.1:45123"), true);

  const sdk = new ShardX();
  await assert.rejects(() => sdk.session(profile, { zeroCdp: true }), /requires CDP/i);
});
