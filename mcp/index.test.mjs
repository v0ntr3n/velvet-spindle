import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

import {
  CONTROL_MODES,
  SUPPORTED_PLATFORMS,
  applyNetworkConditions,
  cleanupProfileState,
  createSecuredMcpHttpServer,
  isAllowedOrigin,
  isValidLoopbackHost,
  resolveHttpToken,
  validateContentLength,
  validateHttpRequest,
  verifyBearerToken,
} from "./security.js";
import {
  ensurePointerForEntry,
  getMotionEntry,
  guardStealthCdpSession,
  invalidateMotionPage,
  pickOffTarget,
  releaseMotionPointer,
} from "./motion.js";
import {
  apiRequest,
  buildStartProfileBody,
  callBusRpc,
  getProfileControlStatus,
  osInputClick,
  osInputDrag,
  osInputKey,
  osInputMove,
  osInputScroll,
  osInputType,
  recordProfileControlState,
  resolveApiTimeoutMs,
  shouldUseOsInputForProfile,
  startProfileViaApi,
  tryRouteHumanClickToOsInput,
  tryRouteHumanMoveToOsInput,
  tryRouteHumanTypeToOsInput,
} from "./api.js";

const HERE = dirname(fileURLToPath(import.meta.url));

function rawHttpRequest({ port, path = "/mcp", method = "POST", headers = {}, body = "" }) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port,
        path,
        method,
        headers,
      },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          let json = null;
          try {
            json = JSON.parse(text);
          } catch {}
          resolve({ status: res.statusCode, headers: res.headers, text, json });
        });
      },
    );
    req.on("error", reject);
    if (body) req.write(body);
    req.end();
  });
}

test("resolveHttpToken prefers MCP_HTTP_TOKEN, falls back to SHARDX_TOKEN, and refuses empty", () => {
  assert.equal(resolveHttpToken({ MCP_HTTP_TOKEN: "mcp-tok", SHARDX_TOKEN: "api-tok" }), "mcp-tok");
  assert.equal(resolveHttpToken({ SHARDX_TOKEN: "api-tok" }), "api-tok");
  assert.equal(resolveHttpToken({ MCP_HTTP_TOKEN: "  trimmed  " }), "trimmed");
  assert.throws(() => resolveHttpToken({}), /refusing to start MCP HTTP transport/i);
  assert.throws(() => resolveHttpToken({ MCP_HTTP_TOKEN: "   ", SHARDX_TOKEN: "" }), /refusing/i);
});

test("Host, Origin, and Bearer validators block DNS rebinding, cross-origin, and bad auth", () => {
  assert.equal(isValidLoopbackHost("127.0.0.1:40326", 40326), true);
  assert.equal(isValidLoopbackHost("localhost:40326", 40326), true);
  assert.equal(isValidLoopbackHost("LOCALHOST:40326", 40326), true);
  assert.equal(isValidLoopbackHost("127.0.0.1", 40326), true);
  assert.equal(isValidLoopbackHost("localhost", 40326), true);
  assert.equal(isValidLoopbackHost("evil.com:40326", 40326), false);
  assert.equal(isValidLoopbackHost("127.0.0.1.evil.com:40326", 40326), false);
  assert.equal(isValidLoopbackHost("localhost.evil.com:40326", 40326), false);
  assert.equal(isValidLoopbackHost("0.0.0.0:40326", 40326), false);
  assert.equal(isValidLoopbackHost("127.0.0.1:9999", 40326), false);
  assert.equal(isValidLoopbackHost("", 40326), false);
  assert.equal(isValidLoopbackHost(undefined, 40326), false);

  assert.equal(isAllowedOrigin(undefined, 40326), true);
  assert.equal(isAllowedOrigin("http://127.0.0.1:40326", 40326), true);
  assert.equal(isAllowedOrigin("http://localhost:40326", 40326), true);
  assert.equal(isAllowedOrigin("https://evil.example", 40326), false);
  assert.equal(isAllowedOrigin("http://evil.example", 40326), false);
  assert.equal(isAllowedOrigin("null", 40326), false);
  assert.equal(isAllowedOrigin("http://localhost:3000", 40326), false);
  assert.equal(isAllowedOrigin("http://127.0.0.1:40325", 40326), false);
  assert.equal(isAllowedOrigin("https://127.0.0.1:40326", 40326), false);
  assert.equal(isAllowedOrigin("http://127.0.0.1.evil.com:40326", 40326), false);

  assert.equal(verifyBearerToken("Bearer secret-123", "secret-123"), true);
  assert.equal(verifyBearerToken("bearer secret-123", "secret-123"), true);
  assert.equal(verifyBearerToken("Bearer wrong", "secret-123"), false);
  assert.equal(verifyBearerToken("Basic c2VjcmV0", "secret-123"), false);
  assert.equal(verifyBearerToken("", "secret-123"), false);
  assert.equal(verifyBearerToken(undefined, "secret-123"), false);
});

test("createSecuredMcpHttpServer enforces Host, Origin, and Bearer auth end-to-end", async (t) => {
  assert.throws(
    () => createSecuredMcpHttpServer({ token: "", handleRequest: async () => {} }),
    /Bearer token/i,
  );

  let handledCount = 0;
  const server = createSecuredMcpHttpServer({
    token: "super-secret-token",
    handleRequest: async (_req, res, parsed) => {
      handledCount += 1;
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true, echo: parsed }));
    },
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const { port } = server.address();

  // 1. DNS rebinding Host rejected with 403
  const badHost = await rawHttpRequest({
    port,
    headers: {
      Host: `attacker.example:${port}`,
      Authorization: "Bearer super-secret-token",
    },
  });
  assert.equal(badHost.status, 403);
  assert.equal(badHost.json?.error, "forbidden host");

  // 2. Cross-origin browser Origin rejected with 403 and no CORS allow header
  for (const origin of ["https://evil.example", "null", "http://localhost:3000"]) {
    const badOrigin = await rawHttpRequest({
      port,
      headers: {
        Host: `127.0.0.1:${port}`,
        Origin: origin,
        Authorization: "Bearer super-secret-token",
      },
    });
    assert.equal(badOrigin.status, 403, `expected 403 for Origin=${origin}`);
    assert.equal(badOrigin.headers["access-control-allow-origin"], undefined);
  }

  // 3. Missing or wrong Bearer token rejected with 401
  const noAuth = await rawHttpRequest({
    port,
    headers: { Host: `127.0.0.1:${port}` },
  });
  assert.equal(noAuth.status, 401);
  assert.equal(noAuth.headers["www-authenticate"], "Bearer");

  const wrongAuth = await rawHttpRequest({
    port,
    headers: {
      Host: `localhost:${port}`,
      Authorization: "Bearer nope",
    },
  });
  assert.equal(wrongAuth.status, 401);

  assert.equal(handledCount, 0, "rejected requests must never reach the MCP transport");

  // 4. Valid Host + Bearer token (no Origin) succeeds
  const payload = JSON.stringify({ jsonrpc: "2.0", id: 1, method: "ping" });
  const ok = await rawHttpRequest({
    port,
    headers: {
      Host: `localhost:${port}`,
      Authorization: "Bearer super-secret-token",
      "Content-Type": "application/json",
    },
    body: payload,
  });
  assert.equal(ok.status, 200);
  assert.deepEqual(ok.json, { ok: true, echo: { jsonrpc: "2.0", id: 1, method: "ping" } });
  assert.equal(handledCount, 1);
});

test("applyNetworkConditions avoids persistent Network.enable and always cleans up", async () => {
  // Path 1: direct emulation works without ever enabling Network
  const calls1 = [];
  let detached1 = false;
  await applyNetworkConditions(
    {
      send: async (method, params) => {
        calls1.push({ method, params });
      },
      detach: async () => {
        detached1 = true;
      },
    },
    { offline: false, latency: 50, downloadThroughput: -1, uploadThroughput: -1 },
  );
  assert.deepEqual(
    calls1.map((c) => c.method),
    ["Network.emulateNetworkConditions"],
  );
  assert.equal(detached1, true);

  // Path 2: target requires Network enabled -> transiently enables, then disables + detaches
  const calls2 = [];
  let detached2 = false;
  let attempts = 0;
  await applyNetworkConditions(
    {
      send: async (method) => {
        calls2.push(method);
        if (method === "Network.emulateNetworkConditions" && attempts++ === 0) {
          throw new Error("Network agent is not enabled");
        }
      },
      detach: async () => {
        detached2 = true;
      },
    },
    { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 },
  );
  assert.deepEqual(calls2, [
    "Network.emulateNetworkConditions",
    "Network.enable",
    "Network.emulateNetworkConditions",
    "Network.disable",
  ]);
  assert.equal(detached2, true);

  // Path 3: error after Network.enable still calls Network.disable and detach
  const calls3 = [];
  let detached3 = false;
  let tries3 = 0;
  await assert.rejects(
    () =>
      applyNetworkConditions(
        {
          send: async (method) => {
            calls3.push(method);
            if (method === "Network.emulateNetworkConditions") {
              throw new Error(tries3++ === 0 ? "Network agent is not enabled" : "target crashed");
            }
          },
          detach: async () => {
            detached3 = true;
          },
        },
        { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 },
      ),
    /target crashed/,
  );
  assert.deepEqual(calls3, [
    "Network.emulateNetworkConditions",
    "Network.enable",
    "Network.emulateNetworkConditions",
    "Network.disable",
  ]);
  assert.equal(detached3, true);
});

test("cleanupProfileState clears all per-profile caches and listeners on stop_profile", async () => {
  const removedListeners = [];
  const unrouted = [];
  let closed = false;
  let detached = false;

  const pageA = {
    off: (event, fn) => removedListeners.push({ event, fn }),
    unroute: async (pattern) => unrouted.push(pattern),
  };
  const dialogFn = () => {};
  const captureFn = () => {};

  const stores = {
    browsers: new Map([
      ["p1", { close: async () => { closed = true; } }],
      ["p2", { close: async () => {} }],
    ]),
    activePage: new Map([
      ["p1", pageA],
      ["p2", {}],
    ]),
    motion: new Map([
      ["p1", { page: pageA, session: { detach: async () => { detached = true; } }, pointer: true }],
      ["p2", { page: {}, session: {}, pointer: false }],
    ]),
    touchClaim: new Map([
      ["p1", true],
      ["p2", false],
    ]),
    dialogHandlers: new Map([
      ["p1", dialogFn],
      ["p2", () => {}],
    ]),
    captures: new Map([
      ["p1", { handler: captureFn, log: [] }],
      ["p2", { handler: () => {}, log: [] }],
    ]),
    mocks: new Map([
      ["p1", new Map([["**/api/**", () => {}]])],
      ["p2", new Map([["**/keep/**", () => {}]])],
    ]),
    controlState: new Map([
      ["p1", { zeroCdp: true, controlMode: "os_input" }],
      ["p2", { zeroCdp: false, controlMode: "auto" }],
    ]),
  };

  await cleanupProfileState("p1", stores);

  assert.equal(closed, true);
  assert.equal(detached, true);
  assert.deepEqual(unrouted, ["**/api/**"]);
  assert.equal(removedListeners.length, 2);
  assert.equal(removedListeners[0].event, "dialog");
  assert.equal(removedListeners[1].event, "requestfinished");

  for (const [name, map] of Object.entries(stores)) {
    assert.equal(map.has("p1"), false, `p1 should be cleared from ${name}`);
    assert.equal(map.has("p2"), true, `p2 should remain untouched in ${name}`);
  }
});

test("mcp/index.js includes Android platform enum and wires security/stealth helpers", () => {
  assert.deepEqual(SUPPORTED_PLATFORMS, ["Windows", "macOS", "Linux", "Android"]);

  const src = readFileSync(join(HERE, "index.js"), "utf8");
  assert.equal(
    src.includes('z.enum(["Windows", "macOS", "Linux"])'),
    false,
    "no platform enum should omit Android",
  );
  const enumMatches = src.match(/platform:\s*z\.enum\(SUPPORTED_PLATFORMS\)\.optional\(\)/g) || [];
  assert.equal(enumMatches.length, 3, "new_fingerprint, create_profile, create_temporary_profile use SUPPORTED_PLATFORMS");

  assert.equal(
    src.includes('client.send("Network.enable")'),
    false,
    "browser_set_network_conditions must not unconditionally call Network.enable",
  );
  assert.ok(src.includes("applyNetworkConditions("), "uses applyNetworkConditions");
  assert.ok(src.includes("cleanupProfileState("), "stop_profile uses cleanupProfileState");
  assert.ok(src.includes("resolveHttpToken("), "HTTP mode requires token via resolveHttpToken");
  assert.ok(src.includes("createSecuredMcpHttpServer("), "HTTP mode uses createSecuredMcpHttpServer");
  assert.equal(src.includes("Runtime.enable"), false, "mcp/index.js must never call Runtime.enable");

  const pkg = JSON.parse(readFileSync(join(HERE, "package.json"), "utf8"));
  assert.equal(pkg.dependencies?.["@proxyshard/shardx"], undefined, "must not depend on @proxyshard/shardx");
});

test("pickOffTarget clamps to viewport bounds and stays off-target", () => {
  const p1 = pickOffTarget({ x: 192, y: 640 }, 1280, 800);
  assert.ok(p1.x >= 1 && p1.x <= 1279 && p1.y >= 1 && p1.y <= 799);
  assert.ok(Math.hypot(p1.x - 192, p1.y - 640) >= 40, "must avoid target near default origin");

  const tiny = pickOffTarget({ x: 1, y: 1 }, 20, 20);
  assert.ok(tiny.x >= 1 && tiny.x <= 19 && tiny.y >= 1 && tiny.y <= 19);
  assert.ok(Math.hypot(tiny.x - 1, tiny.y - 1) >= 10);

  const fallback = pickOffTarget(undefined, 0, -50);
  assert.ok(fallback.x >= 1 && fallback.x <= 1279 && fallback.y >= 1 && fallback.y <= 799);
});

test("Motion session cache scopes per page across tab switches, close, and stealth guard", async () => {
  const makeFakePage = (vw = 1280, vh = 800) => {
    let closed = false;
    const closeHandlers = [];
    const sent = [];
    let detached = false;
    const session = {
      send: async (method, params) => {
        sent.push({ method, params });
        if (method === "Page.getLayoutMetrics") {
          return { cssVisualViewport: { clientWidth: vw, clientHeight: vh } };
        }
        return {};
      },
      detach: async () => {
        detached = true;
      },
    };
    const page = {
      isClosed: () => closed,
      close: () => {
        closed = true;
        for (const fn of closeHandlers) fn();
      },
      once: (ev, fn) => {
        if (ev === "close") closeHandlers.push(fn);
      },
      context: () => ({
        newCDPSession: async () => session,
      }),
    };
    return { page, sent, isDetached: () => detached };
  };

  const motionMap = new Map();
  const tabA = makeFakePage(1000, 700);
  const tabB = makeFakePage(800, 600);

  const entryA = await getMotionEntry(motionMap, "p1", tabA.page);
  await Promise.all([
    ensurePointerForEntry(entryA, tabA.page, { x: 150, y: 560 }),
    ensurePointerForEntry(entryA, tabA.page, { x: 150, y: 560 }),
  ]);
  const createsA = tabA.sent.filter((c) => c.method === "Motion.createPointer");
  assert.equal(createsA.length, 1, "concurrent ensurePointer must emit Motion.createPointer once");
  assert.ok(Math.hypot(createsA[0].params.x - 150, createsA[0].params.y - 560) >= 40);

  // Switch to tab B: creates its own session and pointer without detaching tab A
  const entryB = await getMotionEntry(motionMap, "p1", tabB.page);
  assert.notEqual(entryB, entryA);
  assert.equal(tabA.isDetached(), false);
  await ensurePointerForEntry(entryB, tabB.page, { x: 400, y: 300 });
  assert.equal(tabB.sent.filter((c) => c.method === "Motion.createPointer").length, 1);

  // Switch back to tab A: reuses cached entry and does not re-create pointer
  const entryA2 = await getMotionEntry(motionMap, "p1", tabA.page);
  assert.equal(entryA2, entryA);
  await ensurePointerForEntry(entryA2, tabA.page, { x: 500, y: 300 });
  assert.equal(tabA.sent.filter((c) => c.method === "Motion.createPointer").length, 1);

  // Release pointer on tab A only
  await releaseMotionPointer(motionMap, "p1", tabA.page);
  assert.equal(entryA.pointer, false);
  assert.equal(entryB.pointer, true);

  // Close/invalidate tab B detaches tab B only
  await invalidateMotionPage(motionMap, "p1", tabB.page);
  assert.equal(tabB.isDetached(), true);
  assert.equal(tabA.isDetached(), false);

  // Stealth guard blocks Runtime.enable and Target.setAutoAttach waitForDebuggerOnStart
  const guarded = guardStealthCdpSession({
    send: async (m) => ({ ok: m }),
    detach: async () => {},
  });
  await assert.rejects(() => guarded.send("Runtime.enable"), /stealth-unsafe/);
  await assert.rejects(
    () => guarded.send("Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: true }),
    /stealth-unsafe/,
  );
  assert.deepEqual(await guarded.send("Motion.tap", { button: "left" }), { ok: "Motion.tap" });
});

test("apiRequest enforces AbortController timeout and handles non-JSON and network errors cleanly", async (t) => {
  assert.equal(resolveApiTimeoutMs({}), 30_000);
  assert.equal(resolveApiTimeoutMs({ SHARDX_API_TIMEOUT_MS: "1234" }), 1234);
  assert.equal(resolveApiTimeoutMs({ SHARDX_API_TIMEOUT_MS: "-5" }), 30_000);

  const sockets = new Set();
  const server = http.createServer((req, res) => {
    if (req.url === "/hang") {
      // Intentionally never respond to trigger AbortController timeout
      return;
    }
    if (req.url === "/html-502") {
      res.writeHead(502, { "Content-Type": "text/html" });
      res.end("<html><body>Bad Gateway</body></html>");
      return;
    }
    if (req.url === "/bad-json-200") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end("{not valid json");
      return;
    }
    if (req.url === "/json-400") {
      res.writeHead(400, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "bad profile id" }));
      return;
    }
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: true, auth: req.headers.authorization || null }));
  });
  server.on("connection", (sock) => {
    sockets.add(sock);
    sock.on("close", () => sockets.delete(sock));
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(async () => {
    for (const s of sockets) s.destroy();
    await new Promise((resolve) => server.close(resolve));
  });

  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  // 1. Hung response aborts cleanly within timeoutMs
  await assert.rejects(
    () => apiRequest(base, "/hang", { timeoutMs: 80 }),
    /GET \/hang → request timed out after 80ms/,
  );

  // 2. Non-JSON 502 error preserves HTTP status and text snippet
  await assert.rejects(
    () => apiRequest(base, "/html-502", { timeoutMs: 1000 }),
    /GET \/html-502 → HTTP 502: <html><body>Bad Gateway<\/body><\/html>/,
  );

  // 3. Malformed JSON with application/json 200 fails cleanly
  await assert.rejects(
    () => apiRequest(base, "/bad-json-200", { timeoutMs: 1000 }),
    /GET \/bad-json-200 → invalid JSON response \(HTTP 200\)/,
  );

  // 4. JSON error uses data.error
  await assert.rejects(
    () => apiRequest(base, "/json-400", { timeoutMs: 1000 }),
    /GET \/json-400 → bad profile id/,
  );

  // 5. Network failure (closed port) wraps cleanly
  await assert.rejects(
    () => apiRequest("http://127.0.0.1:1", "/profiles", { timeoutMs: 1000 }),
    /GET \/profiles → network error:/,
  );

  // 6. Happy path sends Bearer token and parses JSON
  const ok = await apiRequest(base, "/ok", { token: "tok-123", timeoutMs: 1000 });
  assert.deepEqual(ok, { ok: true, auth: "Bearer tok-123" });
});

test("security.js validates IPv6 [::1] Host/Origin, header case/whitespace, Content-Length, and oversized/malformed JSON", async (t) => {
  // IPv6 [::1] Host & Origin
  assert.equal(isValidLoopbackHost("[::1]:40326", 40326), true);
  assert.equal(isValidLoopbackHost("  [::1]:40326  ", 40326), true);
  assert.equal(isValidLoopbackHost("[::1]", 40326), true);
  assert.equal(isValidLoopbackHost("[::1]:9999", 40326), false);
  assert.equal(isValidLoopbackHost("[::1]:040326", 40326), false);
  assert.equal(isValidLoopbackHost("127.0.0.1 :40326", 40326), false);

  assert.equal(isAllowedOrigin("http://[::1]:40326", 40326), true);
  assert.equal(isAllowedOrigin("http://[::1]:9999", 40326), false);
  assert.equal(isAllowedOrigin("https://[::1]:40326", 40326), false);

  // Header case & whitespace tolerance in validateHttpRequest & verifyBearerToken
  assert.equal(verifyBearerToken("  bearer\tsecret-123  ", "secret-123"), true);
  assert.equal(verifyBearerToken("Bearer secret-123 extra", "secret-123"), false);
  assert.deepEqual(
    validateHttpRequest(
      {
        headers: {
          Host: "[::1]:40326",
          Origin: "http://[::1]:40326",
          Authorization: "  BEARER\tsecret-123 ",
        },
      },
      { expectedPort: 40326, token: "secret-123" },
    ),
    { ok: true },
  );

  // Content-Length edge cases
  assert.deepEqual(validateContentLength(undefined, 1024), { ok: true, length: null });
  assert.deepEqual(validateContentLength(" 128 ", 1024), { ok: true, length: 128 });
  assert.equal(validateContentLength("abc", 1024).status, 400);
  assert.equal(validateContentLength("-5", 1024).status, 400);
  assert.equal(validateContentLength("10, 20", 1024).status, 400);
  assert.equal(validateContentLength("2048", 1024).status, 413);

  // End-to-end HTTP server checks for [::1], oversized body, and malformed JSON
  let handled = 0;
  const server = createSecuredMcpHttpServer({
    token: "tok-r33",
    maxBodyBytes: 64,
    handleRequest: async (_req, res, parsed) => {
      handled += 1;
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true, parsed }));
    },
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const { port } = server.address();

  const ipv6Ok = await rawHttpRequest({
    port,
    headers: {
      Host: `[::1]:${port}`,
      Origin: `http://[::1]:${port}`,
      Authorization: "Bearer tok-r33",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1 }),
  });
  assert.equal(ipv6Ok.status, 200);
  assert.equal(handled, 1);

  const tooBig = await rawHttpRequest({
    port,
    headers: {
      Host: `127.0.0.1:${port}`,
      Authorization: "Bearer tok-r33",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ pad: "x".repeat(120) }),
  });
  assert.equal(tooBig.status, 413);
  assert.equal(tooBig.json?.error, "payload too large");

  const badJson = await rawHttpRequest({
    port,
    headers: {
      Host: `127.0.0.1:${port}`,
      Authorization: "Bearer tok-r33",
      "Content-Type": "application/json",
    },
    body: "{not-json",
  });
  assert.equal(badJson.status, 400);
  assert.equal(badJson.json?.error, "invalid json");

  const chunkedTooBig = await rawHttpRequest({
    port,
    headers: {
      Host: `127.0.0.1:${port}`,
      Authorization: "Bearer tok-r33",
      "Transfer-Encoding": "chunked",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ pad: "y".repeat(120) }),
  });
  assert.equal(chunkedTooBig.status, 413);
  assert.equal(chunkedTooBig.json?.error, "payload too large");

  assert.equal(handled, 1, "rejected oversized/malformed requests must not reach handleRequest");
});

test("MCP Zero-CDP / OS-Input / Control Bus v2 endpoints, smart routing, and cleanup", async (t) => {
  assert.deepEqual(CONTROL_MODES, ["auto", "os_input", "motion_cdp"]);

  const seen = [];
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

      if (req.method === "POST" && req.url === "/profiles/p-zero/start") {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            profile_id: "p-zero",
            pid: 4242,
            headless: false,
            cdp: null,
            cdp_error: null,
            zero_cdp: !!body?.zero_cdp,
            control_mode: body?.control_mode ?? "auto",
          }),
        );
        return;
      }

      if (req.method === "GET" && req.url === "/profiles/p-zero/control") {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            profile_id: "p-zero",
            running: true,
            pid: 4242,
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

      if (req.method === "POST" && req.url.startsWith("/profiles/p-zero/input/")) {
        const op = req.url.split("/").pop();
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ ok: true, op, duration_ms: 85 }));
        return;
      }

      if (req.method === "POST" && req.url === "/profiles/p-zero/bus/rpc") {
        if (body?.method === "unsupported.v1") {
          res.writeHead(409, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              ok: false,
              error: { code: "BUS_RPC_UNSUPPORTED", message: "browser is v1 or disconnected" },
            }),
          );
          return;
        }
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            ok: true,
            result: { method: body?.method, tab_id: body?.tab_id ?? null, params: body?.params ?? {} },
          }),
        );
        return;
      }

      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "not found" }));
    });
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  const callApi = (path, opts = {}) =>
    apiRequest(baseUrl, path, { ...opts, token: "tok-zero", timeoutMs: opts.timeoutMs ?? 5000 });

  const controlState = new Map();

  // 1. startProfileViaApi sends zero_cdp + control_mode and tracks state
  const startRes = await startProfileViaApi(callApi, controlState, {
    id: "p-zero",
    headless: false,
    zero_cdp: true,
    control_mode: "os_input",
  });
  assert.equal(startRes.pid, 4242);
  assert.equal(startRes.cdp, null);
  assert.equal(shouldUseOsInputForProfile(controlState, "p-zero"), true);
  assert.deepEqual(seen.at(-1), {
    method: "POST",
    url: "/profiles/p-zero/start",
    auth: "Bearer tok-zero",
    body: { headless: false, zero_cdp: true, control_mode: "os_input" },
  });

  // 2. profile_control_status hits GET /profiles/:id/control
  const status = await getProfileControlStatus(callApi, "p-zero", controlState);
  assert.equal(status.bus_rpc_v2, true);
  assert.equal(status.os_input_available, true);
  assert.equal(status.recommended_mode, "os_input");

  // 3. All 6 os_* endpoints hit exact Launcher paths and JSON contracts
  await osInputMove(callApi, "p-zero", {
    x: 120,
    y: 240,
    target_width: 80,
    viewport_offset_x: 10,
    viewport_offset_y: 90,
    dpr: 1.5,
  });
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/move");
  assert.deepEqual(seen.at(-1).body, {
    x: 120,
    y: 240,
    target_width: 80,
    viewport_offset_x: 10,
    viewport_offset_y: 90,
    dpr: 1.5,
  });

  await osInputClick(callApi, "p-zero", {
    x: 120,
    y: 240,
    button: "right",
    click_count: 2,
    target_width: 60,
  });
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/click");
  assert.deepEqual(seen.at(-1).body, {
    x: 120,
    y: 240,
    button: "right",
    click_count: 2,
    target_width: 60,
  });

  await osInputDrag(callApi, "p-zero", {
    from_x: 10,
    from_y: 20,
    to_x: 310,
    to_y: 420,
    button: "left",
    dpr: 1,
  });
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/drag");
  assert.deepEqual(seen.at(-1).body, {
    from_x: 10,
    from_y: 20,
    to_x: 310,
    to_y: 420,
    button: "left",
    dpr: 1,
  });

  await osInputType(callApi, "p-zero", { text: "hello zero cdp" });
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/type");
  assert.deepEqual(seen.at(-1).body, { text: "hello zero cdp" });

  await osInputKey(callApi, "p-zero", { key: "Enter", modifiers: ["Control", "Shift"] });
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/key");
  assert.deepEqual(seen.at(-1).body, { key: "Enter", modifiers: ["Control", "Shift"] });

  await osInputScroll(callApi, "p-zero", { x: 400, y: 300, dx: 0, dy: -240, dpr: 2 });
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/scroll");
  assert.deepEqual(seen.at(-1).body, { x: 400, y: 300, dx: 0, dy: -240, dpr: 2 });

  // 4. bus_rpc succeeds and formats structured 409 error cleanly (no [object Object])
  const rpcRes = await callBusRpc(callApi, "p-zero", {
    method: "dom.bounds",
    params: { selector: "#submit" },
    tab_id: "tab-1",
    timeout_ms: 8000,
  });
  assert.equal(rpcRes.ok, true);
  assert.deepEqual(rpcRes.result, {
    method: "dom.bounds",
    tab_id: "tab-1",
    params: { selector: "#submit" },
  });
  await assert.rejects(
    () => callBusRpc(callApi, "p-zero", { method: "unsupported.v1" }),
    /BUS_RPC_UNSUPPORTED: browser is v1 or disconnected/,
  );

  // 5. Smart Zero-CDP routing for human_move, human_click, human_type (no CDP websocket needed)
  const hm = await tryRouteHumanMoveToOsInput(callApi, controlState, {
    profile_id: "p-zero",
    x: 100,
    y: 200,
    offset_x: 5,
    offset_y: -10,
  });
  assert.equal(hm.routed, true);
  assert.equal(hm.result.mode, "os_input");
  assert.equal(hm.result.x, 105);
  assert.equal(hm.result.y, 190);
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/move");
  assert.deepEqual(seen.at(-1).body, { x: 105, y: 190 });

  const hc = await tryRouteHumanClickToOsInput(callApi, controlState, {
    profile_id: "p-zero",
    x: 330,
    y: 440,
    button: "left",
    click_count: 2,
  });
  assert.equal(hc.routed, true);
  assert.equal(hc.result.mode, "os_input");
  assert.equal(hc.result.clicked, "330,440");
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/click");
  assert.deepEqual(seen.at(-1).body, { x: 330, y: 440, button: "left", click_count: 2 });

  const ht = await tryRouteHumanTypeToOsInput(callApi, controlState, {
    profile_id: "p-zero",
    text: "routed typing",
  });
  assert.equal(ht.routed, true);
  assert.equal(ht.result.mode, "os_input");
  assert.equal(ht.result.typed, 13);
  assert.equal(seen.at(-1).url, "/profiles/p-zero/input/type");
  assert.deepEqual(seen.at(-1).body, { text: "routed typing" });

  // Selector-only call in zero_cdp mode fails fast with actionable message instead of hanging on CDP
  await assert.rejects(
    () => tryRouteHumanClickToOsInput(callApi, controlState, { profile_id: "p-zero", selector: "#btn" }),
    /zero_cdp mode/,
  );

  // Normal CDP profile does NOT route to OS-Input
  recordProfileControlState(controlState, "p-cdp", { zero_cdp: false, control_mode: "motion_cdp" });
  assert.deepEqual(
    await tryRouteHumanMoveToOsInput(callApi, controlState, { profile_id: "p-cdp", x: 10, y: 20 }),
    { routed: false },
  );
  assert.deepEqual(
    await tryRouteHumanTypeToOsInput(callApi, controlState, { profile_id: "p-cdp", text: "hi" }),
    { routed: false },
  );

  // Cleanup removes controlState entry so profile returns to default routing
  await cleanupProfileState("p-zero", {
    browsers: new Map(),
    activePage: new Map(),
    motion: new Map(),
    touchClaim: new Map(),
    dialogHandlers: new Map(),
    captures: new Map(),
    mocks: new Map(),
    controlState,
  });
  assert.equal(controlState.has("p-zero"), false);
  assert.equal(shouldUseOsInputForProfile(controlState, "p-zero"), false);

  // Validation checks
  assert.throws(() => buildStartProfileBody({ control_mode: "bogus" }), /invalid control_mode/);
  await assert.rejects(() => osInputMove(callApi, "p-zero", { x: Number.NaN, y: 10 }), /finite number/);
  await assert.rejects(() => osInputType(callApi, "p-zero", { text: "" }), /non-empty string/);
  await assert.rejects(() => osInputKey(callApi, "p-zero", { key: "  " }), /non-empty string/);
  await assert.rejects(() => callBusRpc(callApi, "p-zero", { method: "" }), /non-empty string/);

  // Static wiring checks on mcp/index.js for all new tools and schemas
  const src = readFileSync(join(HERE, "index.js"), "utf8");
  for (const toolName of [
    "profile_control_status",
    "os_move",
    "os_click",
    "os_drag",
    "os_type",
    "os_key",
    "os_scroll",
    "bus_rpc",
  ]) {
    assert.ok(src.includes(`"${toolName}"`), `mcp/index.js should register tool ${toolName}`);
  }
  assert.ok(src.includes("zero_cdp: z.boolean().optional()"), "start_profile exposes zero_cdp");
  assert.ok(src.includes("control_mode: z.enum(CONTROL_MODES).optional()"), "start_profile exposes control_mode");
  assert.ok(src.includes("tryRouteHumanMoveToOsInput("), "human_move wires Zero-CDP routing");
  assert.ok(src.includes("tryRouteHumanClickToOsInput("), "human_click wires Zero-CDP routing");
  assert.ok(src.includes("tryRouteHumanTypeToOsInput("), "human_type wires Zero-CDP routing");
});
