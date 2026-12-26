// Mock-WS tests for Node SDK StealthCdp: verifies ONLY Page.enable is sent on
// connect (zero persistent DOM.enable, zero Runtime.enable, zero Network.enable),
// scoped DOM.enable -> query -> DOM.disable (including on error), browser vs
// page endpoints, Target.createTarget fallback, event skipping, and CDP error
// propagation.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createServer } from "node:net";
import { StealthCdp } from "../dist/index.js";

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
