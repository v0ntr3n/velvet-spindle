// Security, lifecycle cleanup, and CDP stealth helpers for the ShardX MCP server.
// Kept dependency-free (Node built-ins only) so both index.js and node:test can import it directly.

import { createHash, timingSafeEqual } from "node:crypto";
import http from "node:http";

export const SUPPORTED_PLATFORMS = ["Windows", "macOS", "Linux", "Android"];

const LOOPBACK_HOST_RE = /^(127\.0\.0\.1|localhost)(?::([1-9]\d{0,4}))?$/i;
const BEARER_RE = /^Bearer\s+(\S+)$/i;

function sha256(value) {
  return createHash("sha256").update(value, "utf8").digest();
}

/**
 * Resolve the required Bearer token for MCP HTTP transport.
 * Uses MCP_HTTP_TOKEN when set, falling back to SHARDX_TOKEN.
 * Fails closed (throws) when neither is configured so the HTTP server never starts unauthenticated.
 */
export function resolveHttpToken(env = process.env) {
  const token = String(env.MCP_HTTP_TOKEN || env.SHARDX_TOKEN || "").trim();
  if (!token) {
    throw new Error(
      "refusing to start MCP HTTP transport without authentication: set MCP_HTTP_TOKEN or SHARDX_TOKEN",
    );
  }
  return token;
}

/**
 * Validate the HTTP Host header against 127.0.0.1 / localhost only to block DNS rebinding.
 */
export function isValidLoopbackHost(hostHeader, expectedPort = 0) {
  if (typeof hostHeader !== "string" || !hostHeader) return false;
  const m = LOOPBACK_HOST_RE.exec(hostHeader.trim());
  if (!m) return false;
  if (m[2] !== undefined) {
    const port = Number(m[2]);
    if (!Number.isInteger(port) || port < 1 || port > 65535) return false;
    if (expectedPort > 0 && port !== expectedPort) return false;
  }
  return true;
}

/**
 * Reject cross-origin browser requests while permitting non-browser MCP clients
 * (which omit Origin) and exact same-origin loopback requests.
 */
export function isAllowedOrigin(originHeader, expectedPort = 0) {
  if (originHeader === undefined) return true;
  if (typeof originHeader !== "string") return false;
  const raw = originHeader.trim();
  if (!raw || raw.toLowerCase() === "null") return false;
  let parsed;
  try {
    parsed = new URL(raw);
  } catch {
    return false;
  }
  if (parsed.origin !== raw) return false;
  if (parsed.protocol !== "http:") return false;
  if (parsed.hostname !== "127.0.0.1" && parsed.hostname !== "localhost") return false;
  const port = parsed.port ? Number(parsed.port) : 80;
  if (expectedPort > 0 && port !== expectedPort) return false;
  return true;
}

/**
 * Constant-time Bearer token comparison (length-hiding via SHA-256).
 */
export function verifyBearerToken(authHeader, expectedToken) {
  if (typeof authHeader !== "string" || typeof expectedToken !== "string" || !expectedToken) {
    return false;
  }
  const m = BEARER_RE.exec(authHeader.trim());
  if (!m) return false;
  return timingSafeEqual(sha256(m[1]), sha256(expectedToken));
}

/**
 * Validate Host, Origin, and Authorization headers for an incoming MCP HTTP request.
 */
export function validateHttpRequest(req, { expectedPort = 0, token }) {
  if (!isValidLoopbackHost(req.headers?.host, expectedPort)) {
    return { ok: false, status: 403, error: "forbidden host" };
  }
  if (!isAllowedOrigin(req.headers?.origin, expectedPort)) {
    return { ok: false, status: 403, error: "forbidden origin" };
  }
  if (!verifyBearerToken(req.headers?.authorization, token)) {
    return {
      ok: false,
      status: 401,
      error: "unauthorized",
      headers: { "WWW-Authenticate": "Bearer" },
    };
  }
  return { ok: true };
}

/**
 * Create a localhost-hardened HTTP server for the MCP StreamableHTTPServerTransport.
 * Enforces Host validation, Origin rejection, Bearer auth, and body size bounds
 * before delegating to the transport.
 */
export function createSecuredMcpHttpServer({
  token,
  handleRequest,
  maxBodyBytes = 10 * 1024 * 1024,
}) {
  if (typeof token !== "string" || !token.trim()) {
    throw new Error("MCP HTTP server requires a non-empty Bearer token");
  }
  const expectedToken = token.trim();

  const httpServer = http.createServer((req, res) => {
    const addr = httpServer.address();
    const expectedPort = addr && typeof addr === "object" ? addr.port : 0;
    const verdict = validateHttpRequest(req, { expectedPort, token: expectedToken });
    if (!verdict.ok) {
      res.writeHead(verdict.status, {
        "Content-Type": "application/json",
        ...(verdict.headers || {}),
      });
      res.end(JSON.stringify({ error: verdict.error }));
      return;
    }

    const chunks = [];
    let totalBytes = 0;
    let rejected = false;

    req.on("data", (chunk) => {
      if (rejected) return;
      totalBytes += chunk.length;
      if (totalBytes > maxBodyBytes) {
        rejected = true;
        if (!res.headersSent) {
          res.writeHead(413, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ error: "payload too large" }));
        }
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });

    req.on("end", async () => {
      if (rejected) return;
      let parsed;
      try {
        const raw = Buffer.concat(chunks).toString("utf8");
        parsed = raw ? JSON.parse(raw) : undefined;
      } catch {
        parsed = undefined;
      }
      try {
        await handleRequest(req, res, parsed);
      } catch (e) {
        if (!res.headersSent) {
          res.writeHead(500, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ error: String(e) }));
        }
      }
    });
  });

  return httpServer;
}

/**
 * Apply CDP network emulation without leaving Network.enable active.
 * Calls Network.emulateNetworkConditions directly first; if a target insists on
 * enabling the Network domain first, enables it transiently and always calls
 * Network.disable and client.detach() in finally.
 */
export async function applyNetworkConditions(client, params) {
  let enabledNetwork = false;
  try {
    try {
      await client.send("Network.emulateNetworkConditions", params);
    } catch (err) {
      const msg = String(err?.message || err);
      const needsEnable = /network/i.test(msg) && /enable/i.test(msg);
      if (!needsEnable) throw err;
      await client.send("Network.enable");
      enabledNetwork = true;
      await client.send("Network.emulateNetworkConditions", params);
    }
  } finally {
    if (enabledNetwork) {
      await client.send("Network.disable").catch(() => {});
    }
    await client.detach().catch(() => {});
  }
}

/**
 * Clear all per-profile cached handles and listeners when stopping a profile.
 */
export async function cleanupProfileState(
  profileId,
  { browsers, activePage, motion, touchClaim, dialogHandlers, captures, mocks },
) {
  const page = activePage.get(profileId);

  const dialogHandler = dialogHandlers.get(profileId);
  if (dialogHandler) {
    if (page && typeof page.off === "function") {
      try {
        page.off("dialog", dialogHandler);
      } catch {}
    }
    dialogHandlers.delete(profileId);
  }

  const capture = captures.get(profileId);
  if (capture) {
    if (page && typeof page.off === "function") {
      try {
        page.off("requestfinished", capture.handler);
      } catch {}
    }
    captures.delete(profileId);
  }

  const profileMocks = mocks.get(profileId);
  if (profileMocks) {
    if (page && typeof page.unroute === "function") {
      for (const pattern of profileMocks.keys()) {
        try {
          await page.unroute(pattern);
        } catch {}
      }
    }
    mocks.delete(profileId);
  }

  const motionState = motion.get(profileId);
  if (motionState) {
    if (motionState.session && typeof motionState.session.detach === "function") {
      try {
        await motionState.session.detach();
      } catch {}
    }
    motion.delete(profileId);
  }

  activePage.delete(profileId);
  touchClaim.delete(profileId);

  const browser = browsers.get(profileId);
  if (browser) {
    try {
      await browser.close();
    } catch {}
    browsers.delete(profileId);
  }
}
