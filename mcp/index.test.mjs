import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

import {
  SUPPORTED_PLATFORMS,
  applyNetworkConditions,
  cleanupProfileState,
  createSecuredMcpHttpServer,
  isAllowedOrigin,
  isValidLoopbackHost,
  resolveHttpToken,
  verifyBearerToken,
} from "./security.js";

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
});
