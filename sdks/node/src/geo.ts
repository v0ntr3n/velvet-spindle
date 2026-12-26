// Live geo lookup for proxies — mirrors `geo_check_via` in
// `src-tauri/src/proxy.rs`. Supports the same three providers
// (ip-api.com / ipapi.co / ipwho.is). HTTP/HTTPS proxies use undici's
// ProxyAgent; SOCKS5 uses socks-proxy-agent (the only well-supported
// fetch-compatible SOCKS5 dispatcher in Node land).
import { Pool, ProxyAgent, fetch as undiciFetch } from "undici";
import { SocksProxyAgent } from "socks-proxy-agent";
import { request as httpRequest, type IncomingMessage } from "node:http";
import { request as httpsRequest } from "node:https";

import type { ParsedProxy } from "./proxy.js";
import { ProxyTlsError, connectProxyTls } from "./proxyTls.js";

/**
 * undici through an https proxy: the connection to the proxy is ours (connectProxyTls: the
 * same check as the TLS probe, no SNI for an IP), the sites behind it go through undici's own
 * TLS with the public roots. undici's `proxyTls` would send the proxy's IP as SNI.
 */
export function tlsProxyAgent(p: ParsedProxy, timeoutMs = 8000): ProxyAgent {
  return new ProxyAgent({
    uri: proxyUrl(p, "https"),
    clientFactory: (origin, opts) => new Pool(origin, {
      ...(opts as Pool.Options),
      connect: (_o, cb) => {
        connectProxyTls(p.host, p.port, timeoutMs, { stickyPath: p.tlsStickyPath })
          .then(({ socket }) => cb(null, socket), (e: Error) => cb(e, null));
      },
    }),
  });
}

export type GeoProvider = "ip-api.com" | "ipapi.co" | "ipwho.is";

export interface GeoInfo {
  ip: string;
  country: string;
  /** ISO-3166 alpha-2. */
  countryCode: string;
  region: string;
  city: string;
  isp: string;
  /** IANA. */
  timezone: string;
  latitude: number;
  longitude: number;
  provider: string;
  /** Comma-separated ISO-639-1; only ipapi.co populates it. */
  languages?: string;
}

const URLS: Record<string, string> = {
  "ip-api.com": "http://ip-api.com/json/?fields=status,message,query,country,countryCode,regionName,city,isp,timezone,lat,lon",
  "ipapi.co":   "https://ipapi.co/json/",
  "ipwho.is":   "https://ipwho.is/",
};

function proxyUrl(p: ParsedProxy, scheme: string): string {
  if (p.username || p.password) {
    const u = encodeURIComponent(p.username ?? "");
    const pw = encodeURIComponent(p.password ?? "");
    return `${scheme}://${u}:${pw}@${p.host}:${p.port}`;
  }
  return `${scheme}://${p.host}:${p.port}`;
}

async function fetchJson(url: string, proxy: ParsedProxy | null, timeoutMs: number): Promise<unknown> {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), timeoutMs);
  try {
    if (!proxy) {
      const r = await undiciFetch(url, { signal: ctl.signal });
      if (!r.ok) throw new Error(`geo HTTP ${r.status}`);
      return await r.json();
    }
    if (proxy.scheme === "socks5") {
      // socks-proxy-agent works with the global fetch on Node 18+
      // by piggy-backing onto http(s).request via dispatcher fallback.
      // We hand-roll a request through http/https so we keep dependency
      // surface small and DNS resolves through the proxy.
      const agent = new SocksProxyAgent(proxyUrl(proxy, "socks5h"));
      return await new Promise((resolve, reject) => {
        const u = new URL(url);
        const reqFn = u.protocol === "https:" ? httpsRequest : httpRequest;
        const req = reqFn({
          host: u.hostname,
          port: u.port || (u.protocol === "https:" ? 443 : 80),
          path: u.pathname + u.search,
          method: "GET",
          agent,
          signal: ctl.signal,
        }, (res: IncomingMessage) => {
          const chunks: Buffer[] = [];
          res.on("data", (c: Buffer) => chunks.push(c));
          res.on("end", () => {
            if (typeof res.statusCode === "number" && (res.statusCode < 200 || res.statusCode >= 300)) {
              reject(new Error(`geo HTTP ${res.statusCode}`));
              return;
            }
            try { resolve(JSON.parse(Buffer.concat(chunks).toString("utf8"))); }
            catch (e) { reject(e); }
          });
        });
        req.on("error", reject);
        req.end();
      });
    }
    // HTTP / HTTPS proxy via undici dispatcher; https checked as its TLS probe is.
    const dispatcher = proxy.scheme === "https" ? tlsProxyAgent(proxy, timeoutMs) : new ProxyAgent(proxyUrl(proxy, proxy.scheme));
    const r = await undiciFetch(url, { signal: ctl.signal, dispatcher });
    if (!r.ok) throw new Error(`geo HTTP ${r.status}`);
    return await r.json();
  } finally {
    clearTimeout(timer);
  }
}

const ALL_PROVIDERS: readonly GeoProvider[] = ["ip-api.com", "ipapi.co", "ipwho.is"];

/** Ordered geo provider chain: chosen first, followed by HTTPS fallbacks. */
export function providerChain(chosen: string = "ip-api.com"): string[] {
  const first = chosen.trim() || "ip-api.com";
  return [first, ...ALL_PROVIDERS.filter((p) => p !== first)];
}

export type GeoJsonFetcher = (url: string, proxy: ParsedProxy | null, timeoutMs: number) => Promise<unknown>;

function parseProviderBody(provider: string, body: Record<string, any>): GeoInfo {
  if (!body || typeof body !== "object") {
    throw new Error(`${provider}: response was not a JSON object`);
  }
  const s = (k: string): string => (typeof body[k] === "string" ? body[k] : "");
  const f = (k: string): number => {
    const v = body[k];
    const n = typeof v === "number" ? v : Number(v);
    return Number.isFinite(n) ? n : 0;
  };
  if (body["error"] === true || body["success"] === false) {
    const why = s("reason") || s("message") || "refused";
    throw new Error(`${provider}: ${why}`);
  }

  let info: GeoInfo;
  if (provider === "ip-api.com") {
    if (s("status") === "fail") throw new Error(`ip-api.com: ${s("message") || "unknown error"}`);
    info = {
      ip: s("query"), country: s("country"), countryCode: s("countryCode"),
      region: s("regionName"), city: s("city"), isp: s("isp"),
      timezone: s("timezone"), latitude: f("lat"), longitude: f("lon"),
      provider,
    };
  } else if (provider === "ipapi.co") {
    info = {
      ip: s("ip"), country: s("country_name"), countryCode: s("country_code"),
      region: s("region"), city: s("city"), isp: s("org"),
      timezone: s("timezone"), latitude: f("latitude"), longitude: f("longitude"),
      provider, languages: s("languages"),
    };
  } else if (provider === "ipwho.is") {
    const conn = (body["connection"] && typeof body["connection"] === "object") ? body["connection"] : {};
    const tz = (body["timezone"] && typeof body["timezone"] === "object") ? body["timezone"] : {};
    info = {
      ip: s("ip"), country: s("country"), countryCode: s("country_code"),
      region: s("region"), city: s("city"),
      isp: (typeof conn.isp === "string" ? conn.isp : "") || "",
      timezone: (typeof tz.id === "string" ? tz.id : "") || "",
      latitude: f("latitude"), longitude: f("longitude"),
      provider,
    };
  } else {
    info = {
      ip: s("query") || s("ip"), country: s("country"), countryCode: s("countryCode") || s("country_code"),
      region: "", city: "", isp: "", timezone: s("timezone"),
      latitude: 0, longitude: 0, provider,
    };
  }
  if (!info.ip.trim()) {
    throw new Error(`${provider}: answered without an IP`);
  }
  return info;
}

function isProxyTlsRefusal(err: unknown, proxy: ParsedProxy | null): boolean {
  if (!proxy || proxy.scheme !== "https") return false;
  if (err instanceof ProxyTlsError) return true;
  const cause = (err as { cause?: unknown } | null)?.cause;
  return cause instanceof ProxyTlsError;
}

/**
 * Probe the geo `proxy` exits at, or direct geo when `proxy` is null.
 * Tries `provider` first, then falls back through the remaining HTTPS
 * providers (`ipapi.co`, `ipwho.is`) — matching launcher `geo_check_via`.
 * Throws if every provider in the chain fails (or immediately on a proxy TLS
 * certificate refusal).
 */
export async function geoCheckVia(
  proxy: ParsedProxy | null,
  provider: GeoProvider | string = "ip-api.com",
  fetcher: GeoJsonFetcher = fetchJson,
): Promise<GeoInfo> {
  const failures: string[] = [];
  for (const p of providerChain(provider)) {
    const url = URLS[p] ?? URLS["ip-api.com"];
    try {
      const body = await fetcher(url, proxy, 8000) as Record<string, any>;
      return parseProviderBody(p, body);
    } catch (err) {
      if (isProxyTlsRefusal(err, proxy)) throw err;
      const msg = (err as { cause?: { message?: string }; message?: string })?.cause?.message
        ?? (err as Error)?.message
        ?? String(err);
      failures.push(`${p}: ${msg}`);
    }
  }
  throw new Error(`every geo source failed — ${failures.join("; ")}`);
}
