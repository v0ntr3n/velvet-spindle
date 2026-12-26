// Mock-WS tests for Node SDK StealthCdp: verifies ONLY Page.enable is sent on
// connect (zero persistent DOM.enable, zero Runtime.enable, zero Network.enable),
// scoped DOM.enable -> query -> DOM.disable (including on error), browser vs
// page endpoints, Target.createTarget fallback, event skipping, and CDP error
// propagation.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createServer } from "node:net";
import { Motion, StealthCdp } from "../dist/index.js";

const WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

function wsTextFrame(text) {
  const payload = Buffer.from(text, "utf8");
  let header;
  if (payload.length < 126) {
    header = Buffer.from([0x81, payload.length]);
  } else if (payload.length < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x81;
    header[1] = 126;
    header.writeUInt16BE(payload.length, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x81;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(payload.length), 2);
  }
  return Buffer.concat([header, payload]);
}

function tryReadClientFrame(buf) {
  if (buf.length < 2) return null;
  const opcode = buf[0] & 0x0f;
  const masked = (buf[1] & 0x80) !== 0;
  let len = buf[1] & 0x7f;
  let off = 2;
  if (len === 126) {
    if (buf.length < off + 2) return null;
    len = buf.readUInt16BE(off);
    off += 2;
  } else if (len === 127) {
    if (buf.length < off + 8) return null;
    len = Number(buf.readBigUInt64BE(off));
    off += 8;
  }
  const maskLen = masked ? 4 : 0;
  if (buf.length < off + maskLen + len) return null;
  const mask = masked ? buf.subarray(off, off + 4) : null;
  off += maskLen;
  const payload = Buffer.from(buf.subarray(off, off + len));
  if (mask) {
    for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
  }
  return { opcode, payload, consumed: off + len };
}

async function startMockCdp({ path, existingPage = true, failMethod = null }) {
  const seen = [];
  const server = createServer((sock) => {
    let upgraded = false;
    let buf = Buffer.alloc(0);
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (!upgraded) {
        const idx = buf.indexOf("\r\n\r\n");
        if (idx === -1) return;
        const rawHdr = buf.subarray(0, idx).toString("latin1");
        buf = buf.subarray(idx + 4);
        const keyMatch = rawHdr.match(/Sec-WebSocket-Key:\s*([^\r\n]+)/i);
        const accept = createHash("sha1").update(keyMatch[1].trim() + WS_MAGIC).digest("base64");
        sock.write(
          "HTTP/1.1 101 Switching Protocols\r\n" +
          "Upgrade: websocket\r\n" +
          "Connection: Upgrade\r\n" +
          `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
        );
        upgraded = true;
      }
      while (true) {
        const frame = tryReadClientFrame(buf);
        if (!frame) break;
        buf = buf.subarray(frame.consumed);
        if (frame.opcode === 0x8) {
          sock.end();
          return;
        }
        if (frame.opcode !== 0x1) continue;
        const req = JSON.parse(frame.payload.toString("utf8"));
        seen.push({ method: req.method, sessionId: req.sessionId ?? null, params: req.params });

        // Interleave an async CDP event before replying to verify event skipping.
        sock.write(wsTextFrame(JSON.stringify({ method: "Page.frameStartedLoading", params: { frameId: "F1" } })));

        if (failMethod && req.method === failMethod) {
          sock.write(wsTextFrame(JSON.stringify({ id: req.id, error: { code: -32000, message: "boom" } })));
          continue;
        }
        let result = {};
        if (req.method === "Target.getTargets") {
          result = { targetInfos: existingPage ? [{ targetId: "T1", type: "page" }] : [] };
        } else if (req.method === "Target.createTarget") {
          result = { targetId: "T_NEW" };
        } else if (req.method === "Target.attachToTarget") {
          result = { sessionId: "S1" };
        } else if (req.method === "Page.navigate") {
          result = { frameId: "F1", loaderId: "L1" };
        } else if (req.method === "DOM.getDocument") {
          result = { root: { nodeId: 1 } };
        } else if (req.method.startsWith("Motion.")) {
          result = { durationMs: 42 };
        }
        sock.write(wsTextFrame(JSON.stringify({ id: req.id, result })));
      }
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  return {
    url: `ws://127.0.0.1:${port}${path}`,
    seen,
    stop: () => new Promise((resolve) => server.close(resolve)),
  };
}

test("StealthCdp on browser endpoint enables only Page persistently and scopes DOM.enable/disable around DOM calls", async () => {
  const mock = await startMockCdp({ path: "/devtools/browser/test" });
  try {
    const cdp = await StealthCdp.connect(mock.url);
    assert.equal(cdp.sessionId, "S1");
    const nav = await cdp.navigate("https://example.com");
    assert.equal(nav.frameId, "F1");
    const doc = await cdp.send("DOM.getDocument", {});
    assert.equal(doc.root.nodeId, 1);
    await cdp.close();

    const methods = mock.seen.map((s) => s.method);
    assert.deepEqual(methods, [
      "Target.getTargets",
      "Target.attachToTarget",
      "Page.enable",
      "Page.navigate",
      "DOM.enable",
      "DOM.getDocument",
      "DOM.disable",
      "Browser.close",
    ]);
    assert.ok(!methods.includes("Runtime.enable"));
    assert.ok(!methods.includes("Network.enable"));
    assert.ok(!methods.includes("Performance.enable"));
    assert.ok(!methods.includes("Log.enable"));
    assert.equal(mock.seen[2].sessionId, "S1");
    assert.equal(mock.seen[3].sessionId, "S1");
    assert.equal(mock.seen[4].sessionId, "S1");
    assert.equal(mock.seen[5].sessionId, "S1");
    assert.equal(mock.seen[6].sessionId, "S1");
    assert.equal(mock.seen[7].sessionId, null, "Browser.close omits sessionId");
  } finally {
    await mock.stop();
  }
});

test("StealthCdp creates a target when none exists and surfaces CDP errors", async () => {
  const mock = await startMockCdp({ path: "/devtools/browser/empty", existingPage: false, failMethod: "Motion.createPointer" });
  try {
    const cdp = await StealthCdp.connect(mock.url);
    assert.equal(cdp.sessionId, "S1");
    await assert.rejects(() => cdp.send("Motion.createPointer", { x: 1, y: 2 }), /Motion\.createPointer error/);
    await cdp.close();

    const methods = mock.seen.map((s) => s.method);
    assert.deepEqual(methods, [
      "Target.getTargets",
      "Target.createTarget",
      "Target.attachToTarget",
      "Page.enable",
      "Motion.createPointer",
      "Browser.close",
    ]);
  } finally {
    await mock.stop();
  }
});

test("StealthCdp on page endpoint skips Target.* and enables only Page on connect", async () => {
  const mock = await startMockCdp({ path: "/devtools/page/test" });
  try {
    const cdp = await StealthCdp.connect(mock.url);
    assert.equal(cdp.sessionId, null);
    await cdp.navigate("https://example.com");
    await cdp.close();

    assert.deepEqual(mock.seen.map((s) => s.method), [
      "Page.enable",
      "Page.navigate",
      "Browser.close",
    ]);
    assert.ok(mock.seen.every((s) => s.sessionId === null));
  } finally {
    await mock.stop();
  }
});

test("StealthCdp always calls DOM.disable on DOM error and batches withDom()", async () => {
  const mock = await startMockCdp({ path: "/devtools/page/dom-err", failMethod: "DOM.querySelector" });
  try {
    const cdp = await StealthCdp.connect(mock.url);
    await assert.rejects(() => cdp.send("DOM.querySelector", { nodeId: 1, selector: "#x" }), /DOM\.querySelector error/);

    // Multi-step withDom shares one DOM.enable/DOM.disable even when second step throws.
    await assert.rejects(
      () => cdp.withDom(async (c) => {
        const doc = await c.send("DOM.getDocument", {});
        assert.equal(doc.root.nodeId, 1);
        await c.send("DOM.querySelector", { nodeId: 1, selector: "#x" });
      }),
      /DOM\.querySelector error/,
    );
    await cdp.close();

    assert.deepEqual(mock.seen.map((s) => s.method), [
      "Page.enable",
      "DOM.enable",
      "DOM.querySelector",
      "DOM.disable",
      "DOM.enable",
      "DOM.getDocument",
      "DOM.querySelector",
      "DOM.disable",
      "Browser.close",
    ]);
  } finally {
    await mock.stop();
  }
});

test("Motion.fromCdp drives Motion domain over StealthCdp and detach is a safe no-op", async () => {
  const mock = await startMockCdp({ path: "/devtools/browser/motion" });
  try {
    const cdp = await StealthCdp.connect(mock.url);
    const motion = Motion.fromCdp(cdp);
    await motion.createPointer(15, 25);
    assert.equal(await motion.glideTo(320, 240, 120), 42);
    assert.equal(await motion.tap(), 42);
    assert.equal(await motion.enterText("hello"), 42);
    assert.equal(await motion.wheel(120), 42);
    await motion.detach();
    // StealthCdp remains usable after Motion.detach() until caller calls cdp.close().
    await cdp.navigate("https://example.com");
    await cdp.close();

    assert.deepEqual(
      mock.seen.map((s) => [s.method, s.sessionId]),
      [
        ["Target.getTargets", null],
        ["Target.attachToTarget", null],
        ["Page.enable", "S1"],
        ["Motion.createPointer", "S1"],
        ["Motion.glideTo", "S1"],
        ["Motion.tap", "S1"],
        ["Motion.enterText", "S1"],
        ["Motion.wheel", "S1"],
        ["Page.navigate", "S1"],
        ["Browser.close", null],
      ],
    );
  } finally {
    await mock.stop();
  }
});

test("StealthCdp closed-socket guard rejects sends after close() and remote disconnect", async () => {
  const mock = await startMockCdp({ path: "/devtools/page/closed-guard" });
  try {
    const cdp = await StealthCdp.connect(mock.url);
    assert.equal(cdp.closed, false);
    await cdp.close();
    assert.equal(cdp.closed, true);
    await cdp.close(); // idempotent

    const countAtClose = mock.seen.length;
    await assert.rejects(() => cdp.send("Page.navigate", { url: "https://a.test" }), /closed/i);
    await assert.rejects(() => cdp.navigate("https://b.test"), /closed/i);
    await assert.rejects(() => cdp.withDom(async () => 1), /closed/i);
    await assert.rejects(() => cdp.waitForLoad({ timeoutMs: 200 }), /closed/i);
    assert.equal(mock.seen.length, countAtClose, "closed guard must not transmit frames");
  } finally {
    await mock.stop();
  }
});

test("StealthCdp waitForLoad uses purely Page.* events, ignores subframes, and resets across navigations", async () => {
  const seen = [];
  const sockets = [];
  const server = createServer((sock) => {
    sockets.push(sock);
    let upgraded = false;
    let buf = Buffer.alloc(0);
    let navCount = 0;
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (!upgraded) {
        const idx = buf.indexOf("\r\n\r\n");
        if (idx === -1) return;
        const rawHdr = buf.subarray(0, idx).toString("latin1");
        buf = buf.subarray(idx + 4);
        const keyMatch = rawHdr.match(/Sec-WebSocket-Key:\s*([^\r\n]+)/i);
        const accept = createHash("sha1").update(keyMatch[1].trim() + WS_MAGIC).digest("base64");
        sock.write(
          "HTTP/1.1 101 Switching Protocols\r\n" +
          "Upgrade: websocket\r\n" +
          "Connection: Upgrade\r\n" +
          `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
        );
        upgraded = true;
      }
      while (true) {
        const frame = tryReadClientFrame(buf);
        if (!frame) break;
        buf = buf.subarray(frame.consumed);
        if (frame.opcode === 0x8) {
          sock.end();
          return;
        }
        if (frame.opcode !== 0x1) continue;
        const req = JSON.parse(frame.payload.toString("utf8"));
        seen.push(req.method);
        if (req.method === "Page.navigate") {
          navCount += 1;
          const n = navCount;
          if (n === 1) {
            // Fast nav: loadEventFired arrives before Page.navigate reply returns.
            sock.write(wsTextFrame(JSON.stringify({ method: "Page.frameStartedLoading", params: { frameId: "TOP" } })));
            sock.write(wsTextFrame(JSON.stringify({ method: "Page.domContentEventFired", params: { timestamp: 1 } })));
            sock.write(wsTextFrame(JSON.stringify({ method: "Page.loadEventFired", params: { timestamp: 2 } })));
            sock.write(wsTextFrame(JSON.stringify({ id: req.id, result: { frameId: "TOP", loaderId: "L1" } })));
          } else if (n === 2) {
            // Slow nav: reply first, then subframe noise, then DCL, then top-frame load.
            sock.write(wsTextFrame(JSON.stringify({ id: req.id, result: { frameId: "TOP", loaderId: "L2" } })));
            setTimeout(() => {
              // Subframe stop should NOT satisfy top-frame waitForLoad.
              sock.write(wsTextFrame(JSON.stringify({ method: "Page.frameStartedLoading", params: { frameId: "SUB" } })));
              sock.write(wsTextFrame(JSON.stringify({ method: "Page.frameStoppedLoading", params: { frameId: "SUB" } })));
              sock.write(wsTextFrame(JSON.stringify({ method: "Page.domContentEventFired", params: { timestamp: 3 } })));
            }, 15);
            setTimeout(() => {
              sock.write(wsTextFrame(JSON.stringify({ method: "Page.loadEventFired", params: { timestamp: 4 } })));
            }, 40);
          } else {
            // Nav 3: never finishes loading -> waitForLoad should reject on timeout or close.
            sock.write(wsTextFrame(JSON.stringify({ id: req.id, result: { frameId: "TOP", loaderId: "L3" } })));
          }
          continue;
        }
        sock.write(wsTextFrame(JSON.stringify({ id: req.id, result: {} })));
      }
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  try {
    const cdp = await StealthCdp.connect(`ws://127.0.0.1:${port}/devtools/page/load`);
    await cdp.navigate("https://first.test");
    await cdp.waitForLoad({ timeoutMs: 500 });

    await cdp.navigate("https://second.test");
    await cdp.waitForLoad({ waitUntil: "domcontentloaded", timeoutMs: 500 });
    await cdp.waitForLoad({ timeoutMs: 500 });

    await cdp.navigate("https://stalled.test");
    await assert.rejects(() => cdp.waitForLoad({ timeoutMs: 60 }), /timed out/);

    // Remote socket close rejects in-flight waitForLoad and sets closed = true.
    const waitPending = cdp.waitForLoad({ timeoutMs: 5000 });
    sockets[0].destroy();
    await assert.rejects(() => waitPending, /closed/i);
    assert.equal(cdp.closed, true);
    await assert.rejects(() => cdp.send("Page.reload", {}), /closed/i);

    assert.ok(!seen.includes("Runtime.enable"));
    assert.ok(!seen.includes("Runtime.evaluate"));
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test("Motion.ensurePointer creates pointer once off-target, tracks pointerPos, and resets on destroyPointer", async () => {
  const calls = [];
  const transport = {
    async send(method, params) {
      calls.push({ method, params });
      if (method === "Page.getLayoutMetrics") {
        return { cssVisualViewport: { clientWidth: 1000, clientHeight: 800 } };
      }
      if (method.startsWith("Motion.")) return { durationMs: 25 };
      return {};
    },
  };

  const motion = Motion.fromCdp(transport);
  assert.equal(motion.pointerPos, null);

  // Target near (120, 96) forces fallback off-target at (850, 680).
  await Promise.all([
    motion.glideTo(120, 96, 80),
    motion.glideTo(500, 300, 100),
  ]);
  assert.deepEqual(motion.pointerPos, { x: 500, y: 300 });
  await motion.dragTo(620, 340);
  assert.deepEqual(motion.pointerPos, { x: 620, y: 340 });
  // ensurePointer after initialization is a no-op.
  const reused = await motion.ensurePointer({ x: 10, y: 10 });
  assert.deepEqual(reused, { x: 620, y: 340 });

  const creates = calls.filter((c) => c.method === "Motion.createPointer");
  assert.equal(creates.length, 1, "expected exactly 1 Motion.createPointer across concurrent glide/drag/ensure");
  assert.deepEqual(creates[0].params, { x: 850, y: 680 });

  await motion.destroyPointer();
  assert.equal(motion.pointerPos, null);

  // After destroyPointer, ensurePointer() with omitted target uses viewport origin offset and falls back on layout error.
  const fallbackMotion = Motion.fromCdp({
    async send(method, params) {
      calls.push({ method, params });
      if (method === "Page.getLayoutMetrics") throw new Error("unavailable");
      return { durationMs: 10 };
    },
  });
  const origin = await fallbackMotion.ensurePointer();
  assert.deepEqual(origin, { x: 1280 * 0.12, y: 800 * 0.12 });
  assert.deepEqual(fallbackMotion.pointerPos, origin);
});
