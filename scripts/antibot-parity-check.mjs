#!/usr/bin/env node
// Deterministic, zero-dependency local anti.bot client-probe parity harness.
// Spins up a local HTTP server (127.0.0.1, Chromium secure context — NEVER
// contacts anti.bot or any external host) and executes every major client-side
// probe category side-by-side across Stock Google Chrome and ShardX profiles.
//
// Usage:
//   node scripts/antibot-parity-check.mjs [--strict] [--simulate-launcher-fixes]
//                                         [--legacy-launcher] [--check-api <port>]
//                                         [--json [out.json]] [--targets a,b|none]
//                                         [--skip-media-perm] [--skip-webrtc]
//                                         [--force-dpr|--no-force-dpr]
//                                         [--keep-temp] [--timeout-ms 25000]

import { spawn, spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { inferWebglVendor, validateDirectory } from "./fingerprint-schema.mjs";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const FINGERPRINTS_DIR = path.resolve(ROOT, "fingerprints");
const LAUNCH_RS_PATH = path.resolve(ROOT, "src-tauri", "src", "launch.rs");

const DEFAULT_STOCK_CHROME = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
const DEFAULT_SHARDX =
  "C:\\Users\\Tranv\\Downloads\\ShardBrowser-Full-win-x64\\runtime\\ShardX-Windows\\chrome.exe";
const DEFAULT_PROFILE1_JSON =
  "C:\\Users\\Tranv\\AppData\\Roaming\\shardx-launcher\\profiles\\a9936545-67fa-4af6-84ee-6a4aa6743a25.json";
const DEFAULT_WIDEVINE_CACHE =
  "C:\\Users\\Tranv\\AppData\\Roaming\\shardx-launcher\\widevine-cdm";

const WINDOWS11_WEBGPU_FEATURES = new Set([
  "subgroup-size-control",
  "texture-compression-unaligned",
  "atomic-vec2u-min-max",
]);

const UNPARSED_WEBGPU_LIMIT_KEYS = new Set([
  "maxImmediateSize",
  "maxInterStageShaderComponents",
  "maxStorageBuffersInVertexStage",
  "maxStorageTexturesInVertexStage",
  "maxStorageBuffersInFragmentStage",
  "maxStorageTexturesInFragmentStage",
]);

const DESKTOP_STORAGE_QUOTA_GB = [128, 256, 320, 512];

// 25 Win10 / Win11 probe fonts covering all surface-v1 Sn/Vn font vectors.
const PROBE_FONTS = [
  "Segoe UI Variable",
  "Segoe Fluent Icons",
  "Cascadia Code",
  "Cascadia Mono",
  "Aptos",
  "Sans Serif Collection",
  "Segoe MDL2 Assets",
  "Segoe UI",
  "Segoe UI Emoji",
  "Segoe UI Historic",
  "Segoe UI Symbol",
  "Consolas",
  "Arial",
  "Calibri",
  "Cambria",
  "Georgia",
  "Times New Roman",
  "Verdana",
  "Tahoma",
  "Trebuchet MS",
  "Courier New",
  "Impact",
  "Comic Sans MS",
  "Meiryo",
  "Yu Gothic",
];

const PROBE_EMOJIS = ["🥱", "🥲", "🫠", "🫨"];

const ACCEPT_CH_VALUE =
  "DPR, Sec-CH-DPR, Sec-CH-UA-Full-Version-List, Sec-CH-UA-Platform-Version, " +
  "Sec-CH-UA-Arch, Sec-CH-UA-Bitness, Sec-CH-UA-Model, Sec-CH-UA-WoW64, " +
  "Device-Memory, Viewport-Width";
const CRITICAL_CH_VALUE =
  "DPR, Sec-CH-UA-Full-Version-List, Sec-CH-UA-Platform-Version, Device-Memory";

const HOST_OS =
  process.platform === "win32"
    ? "Windows"
    : process.platform === "darwin"
      ? "macOS"
      : "Linux";

// Canonical Chrome remote Google voice ordering (`Google Deutsch` first, `Google US English` second).
const CANONICAL_GOOGLE_REMOTE_VOICES = [
  "Google Deutsch",
  "Google US English",
  "Google UK English Female",
  "Google UK English Male",
  "Google español",
  "Google español de Estados Unidos",
  "Google français",
  "Google हिन्दी",
  "Google Bahasa Indonesia",
  "Google italiano",
  "Google 日本語",
  "Google 한국의",
  "Google Nederlands",
  "Google polski",
  "Google português do Brasil",
  "Google русский",
  "Google 普通话（中国大陆）",
  "Google 粤語（香港）",
  "Google 國語（臺灣）",
];

// Active resource tracking so abnormal exits still clean up processes & temps.
const activeChildren = new Set();
const activeTempDirs = new Set();

function parseArgs(argv) {
  const opts = {
    stockChrome: process.env.STOCK_CHROME_BIN || DEFAULT_STOCK_CHROME,
    shardx: process.env.SHARDX_BIN || DEFAULT_SHARDX,
    profile1: process.env.SHARDX_PROFILE1_JSON || DEFAULT_PROFILE1_JSON,
    widevineCache: process.env.SHARDX_WIDEVINE_CACHE || DEFAULT_WIDEVINE_CACHE,
    targets: null,
    jsonPath: null,
    jsonStdout: false,
    skipMediaPerm: false,
    skipWebrtc: false,
    skipStatic: false,
    simulateLauncherFixes: true,
    forceDpr: null,
    strict: false,
    checkApiPort: null,
    keepTemp: false,
    timeoutMs: 35000,
    hostWidth: 1536,
    hostHeight: 864,
    hostDpr: 1.25,
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "-h" || a === "--help") {
      opts.help = true;
    } else if (a === "--json") {
      const next = argv[i + 1];
      if (next && !next.startsWith("-")) {
        opts.jsonPath = path.resolve(process.cwd(), argv[++i]);
      } else {
        opts.jsonStdout = true;
      }
    } else if (a.startsWith("--json=")) {
      opts.jsonPath = path.resolve(process.cwd(), a.slice("--json=".length));
    } else if (a === "--targets") {
      opts.targets = argv[++i].split(",").map((s) => s.trim()).filter(Boolean);
    } else if (a.startsWith("--targets=")) {
      opts.targets = a.slice("--targets=".length).split(",").map((s) => s.trim()).filter(Boolean);
    } else if (a === "--skip-media-perm") {
      opts.skipMediaPerm = true;
    } else if (a === "--skip-webrtc") {
      opts.skipWebrtc = true;
    } else if (a === "--skip-static") {
      opts.skipStatic = true;
    } else if (a === "--simulate-launcher-fixes") {
      opts.simulateLauncherFixes = true;
    } else if (a === "--no-simulate-launcher-fixes" || a === "--legacy-launcher") {
      opts.simulateLauncherFixes = false;
    } else if (a === "--force-dpr") {
      opts.forceDpr = true;
    } else if (a === "--no-force-dpr") {
      opts.forceDpr = false;
    } else if (a === "--strict") {
      opts.strict = true;
    } else if (a === "--check-api") {
      const port = Number(argv[++i]);
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        throw new Error(`Invalid port for --check-api: ${port}`);
      }
      opts.checkApiPort = port;
    } else if (a.startsWith("--check-api=")) {
      const port = Number(a.slice("--check-api=".length));
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        throw new Error(`Invalid port for --check-api: ${port}`);
      }
      opts.checkApiPort = port;
    } else if (a === "--keep-temp") {
      opts.keepTemp = true;
    } else if (a === "--timeout-ms") {
      opts.timeoutMs = Number(argv[++i]) || 25000;
    } else if (a.startsWith("--timeout-ms=")) {
      opts.timeoutMs = Number(a.slice("--timeout-ms=".length)) || 25000;
    } else if (a === "--stock-chrome") {
      opts.stockChrome = argv[++i];
    } else if (a === "--shardx") {
      opts.shardx = argv[++i];
    } else if (a === "--profile1") {
      opts.profile1 = argv[++i];
    } else if (a === "--widevine-cache") {
      opts.widevineCache = argv[++i];
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }
  return opts;
}

function profileOsOf(cfg) {
  const plat = String(cfg?.client_hints?.platform || cfg?.navigator?.platform || "").toLowerCase();
  if (plat.startsWith("android") || plat.startsWith("linux arm")) return "Android";
  if (plat.startsWith("win")) return "Windows";
  if (plat.startsWith("mac")) return "macOS";
  if (plat.startsWith("linux")) return "Linux";
  return "";
}

function isMobileConfig(cfg) {
  if (cfg?.client_hints?.mobile === true) return true;
  if (/^android/i.test(String(cfg?.client_hints?.platform || ""))) return true;
  return /android/i.test(String(cfg?.navigator?.user_agent || ""));
}

function applyLauncherMediaDevicesPolicy(cfg, rawMeta, opts) {
  if (!opts.simulateLauncherFixes) return;
  if (rawMeta?.media_devices_custom === true) return;
  if (!isMobileConfig(cfg) && profileOsOf(cfg) === HOST_OS) {
    delete cfg.media_devices;
  }
}

function deepClone(v) {
  return JSON.parse(JSON.stringify(v));
}

function fnv1a64(str) {
  let h = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  for (const b of Buffer.from(str, "utf8")) {
    h ^= BigInt(b);
    h = (h * prime) & mask;
  }
  return h;
}

function normBcp47(tag) {
  if (!tag) return "";
  const base = String(tag).trim().split("#")[0].replace(/[_-]+$/, "");
  const parts = base.replace(/_/g, "-").toLowerCase().split("-").filter(Boolean);
  if (parts.length === 0) return "";
  const map = { iw: "he", in: "id", tl: "fil" };
  parts[0] = map[parts[0]] || parts[0];
  return parts.join("-");
}

function primaryLang(tag) {
  return normBcp47(tag).split("-")[0] || "";
}

function alignSpeechDefaultVoice(cfg, preserveCanonicalRemote = false) {
  const locale = cfg?.navigator?.language;
  if (!locale || String(locale).toLowerCase() === "auto") return;
  const voices = cfg?.speech?.voices;
  if (!Array.isArray(voices) || voices.length === 0) return;

  const targetNorm = normBcp47(locale);
  const targetPrimary = primaryLang(locale);
  const findIdx = (pred) => {
    let idx = voices.findIndex((v) => pred(v) && normBcp47(v.lang) === targetNorm);
    if (idx >= 0) return idx;
    idx = voices.findIndex((v) => pred(v) && primaryLang(v.lang) === targetPrimary);
    if (idx >= 0) return idx;
    idx = voices.findIndex((v) => pred(v) && normBcp47(v.lang) === "en-us");
    if (idx >= 0) return idx;
    return voices.findIndex((v) => pred(v) && primaryLang(v.lang) === "en");
  };

  const sameOsDesktop = Boolean(preserveCanonicalRemote) && !isMobileConfig(cfg);
  const hasLocal = voices.some((v) => v?.local_service === true);
  let targetIdx = -1;
  if (sameOsDesktop && hasLocal) {
    targetIdx = findIdx((v) => v?.local_service === true);
    if (targetIdx < 0) {
      targetIdx = voices.findIndex((v) => v?.local_service === true);
    }
  } else {
    targetIdx = findIdx(() => true);
  }
  if (targetIdx > 0) {
    const [matched] = voices.splice(targetIdx, 1);
    voices.unshift(matched);
  }
  if (sameOsDesktop) {
    const normVoiceName = (name) =>
      String(name || "").replace(/\u00a0/g, " ").trim().replace(/\s+/g, " ").toLowerCase();
    const order = new Map(CANONICAL_GOOGLE_REMOTE_VOICES.map((name, i) => [normVoiceName(name), i]));
    const remoteIndices = [];
    for (let i = 1; i < voices.length; i++) {
      if (voices[i]?.local_service === false) remoteIndices.push(i);
    }
    if (remoteIndices.length > 1) {
      const tagged = remoteIndices.map((idx, pos) => {
        const key = normVoiceName(voices[idx]?.name);
        const rank = order.has(key) ? order.get(key) : Number.MAX_SAFE_INTEGER;
        return { pos, rank, voice: voices[idx] };
      });
      tagged.sort((a, b) => a.rank - b.rank || a.pos - b.pos);
      if (tagged.some((item, pos) => item.pos !== pos)) {
        for (let i = 0; i < remoteIndices.length; i++) {
          voices[remoteIndices[i]] = tagged[i].voice;
        }
      }
    }
  } else if (voices[0]?.local_service === true) {
    const firstRemote = voices.findIndex((v) => v?.local_service === false);
    if (firstRemote >= 0) {
      const remoteIdx = findIdx((v) => v?.local_service === false);
      if (remoteIdx > firstRemote) {
        const [matchedRemote] = voices.splice(remoteIdx, 1);
        voices.splice(firstRemote, 0, matchedRemote);
      }
    }
  }
  voices.forEach((v, i) => {
    v.is_default = i === 0;
  });
}

function normalizeDesktopStorageEstimate(cfg, profileId) {
  if (!cfg?.storage_estimate) return;
  const q = Number(cfg.storage_estimate.quota_gb);
  if (Number.isFinite(q) && Math.abs(q - 10) < 1e-6) {
    const idx = Number(fnv1a64(profileId) % BigInt(DESKTOP_STORAGE_QUOTA_GB.length));
    cfg.storage_estimate.quota_gb = DESKTOP_STORAGE_QUOTA_GB[idx];
  }
}

function sanitizeFingerprintConfig(cfg) {
  // Mirror src-tauri/src/fingerprints.rs sanitize_fingerprint_config for desktop targets.
  if (cfg.webgpu && typeof cfg.webgpu === "object") {
    if (cfg.webgpu.limits && typeof cfg.webgpu.limits === "object") {
      for (const k of Object.keys(cfg.webgpu.limits)) {
        if (cfg.webgpu.limits[k] === null || UNPARSED_WEBGPU_LIMIT_KEYS.has(k)) {
          delete cfg.webgpu.limits[k];
        }
      }
    }
  }
  if (cfg.screen && cfg.window) {
    const availW = Number(cfg.screen.avail_width) || Number(cfg.screen.width) || 0;
    const availH = Number(cfg.screen.avail_height) || Number(cfg.screen.height) || 0;
    const maxOh = availH > 2 ? availH - 2 : Math.max(1, availH);
    const derivedOh = availH > 4 ? availH - 4 : maxOh;
    if (availW > 0 && availH > 0) {
      const ow = Number(cfg.window.outer_width) || availW;
      const oh = Number(cfg.window.outer_height) || derivedOh;
      const nextOw = Math.min(ow, availW);
      const nextOh = oh > maxOh ? derivedOh : oh;
      const chromeH = Math.max(0, oh - (Number(cfg.window.inner_height) || oh - 87)) || 87;
      cfg.window.outer_width = nextOw;
      cfg.window.outer_height = nextOh;
      cfg.window.inner_width = Math.min(Number(cfg.window.inner_width) || nextOw, nextOw);
      cfg.window.inner_height = Math.max(1, nextOh - chromeH);
    }
  }
  return cfg;
}

function clampScreenToHost(cfg, realW, realH, scale) {
  if (!cfg.screen) return;
  const fpW = Number(cfg.screen.width) || 0;
  const fpH = Number(cfg.screen.height) || 0;
  if (fpW <= 0 || fpH <= 0) return;
  const fpAvailW = Number(cfg.screen.avail_width) || fpW;
  const fpAvailH = Number(cfg.screen.avail_height) || fpH;
  const chromeW = Math.max(0, fpW - fpAvailW);
  const chromeH = Math.max(0, fpH - fpAvailH);
  const availW = Math.max(1, realW - chromeW);
  const availH = Math.max(1, realH - chromeH);

  cfg.screen.width = realW;
  cfg.screen.height = realH;
  cfg.screen.avail_width = availW;
  cfg.screen.avail_height = availH;
  cfg.screen.device_pixel_ratio = scale;

  const outerH = Math.max(1, availH - 4);
  cfg.window = cfg.window || {};
  cfg.window.outer_width = availW;
  cfg.window.outer_height = outerH;
  cfg.window.inner_width = availW;
  cfg.window.inner_height = Math.max(1, outerH - 87);
}

function clampWin10(cfg) {
  if (cfg.navigator) cfg.navigator.platform_version = "10.0.0";
  if (cfg.client_hints) cfg.client_hints.platform_version = "10.0.0";
  if (Array.isArray(cfg.webgpu?.features)) {
    cfg.webgpu.features = cfg.webgpu.features.filter((f) => !WINDOWS11_WEBGPU_FEATURES.has(f));
  }
}

function resolveAutoFieldsLocally(cfg, opts) {
  const hostTz = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  const hostLocale = Intl.DateTimeFormat().resolvedOptions().locale || "en-US";
  if (cfg.timezone === "auto") {
    cfg.timezone = hostTz;
  }
  if (cfg.navigator?.language === "auto") {
    const primary = primaryLang(hostLocale) || "en";
    const langs = hostLocale.includes("-")
      ? [hostLocale, primary, "en-US", "en"]
      : [hostLocale, "en-US", "en"];
    const uniqueLangs = [...new Set(langs)];
    cfg.navigator.language = hostLocale;
    cfg.navigator.languages = uniqueLangs;
    cfg.navigator.accept_language = uniqueLangs
      .map((l, i) => (i === 0 ? l : `${l};q=${Math.max(0.1, 1 - i * 0.1).toFixed(1)}`))
      .join(",");
    cfg.icu_locale = hostLocale;
  }
  if (cfg.geolocation?.mode === "auto") {
    delete cfg.geolocation;
  }
  alignSpeechDefaultVoice(cfg, Boolean(opts?.simulateLauncherFixes && profileOsOf(cfg) === HOST_OS));
}

function installWidevineIntoUdd(cacheDir, uddDir) {
  if (!cacheDir || !fs.existsSync(cacheDir)) {
    return { installed: false, reason: `cache absent: ${cacheDir}` };
  }
  const manifestPath = path.join(cacheDir, "manifest.json");
  if (!fs.existsSync(manifestPath)) {
    return { installed: false, reason: "manifest.json missing in widevine cache" };
  }
  const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
  const version = manifest.version;
  if (!version) {
    return { installed: false, reason: "manifest.json missing version" };
  }
  const root = path.join(uddDir, "WidevineCdm");
  const versioned = path.join(root, version);
  fs.mkdirSync(versioned, { recursive: true });
  fs.cpSync(cacheDir, versioned, { recursive: true });
  fs.writeFileSync(
    path.join(root, "latest-component-updated-widevine-cdm"),
    JSON.stringify({ Path: versioned }),
    "utf8",
  );
  return { installed: true, version, path: versioned };
}

function killProcessTree(pid) {
  if (!pid) return;
  try {
    if (process.platform === "win32") {
      spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"], {
        stdio: "ignore",
        windowsHide: true,
      });
    } else {
      try {
        process.kill(-pid, "SIGKILL");
      } catch {
        process.kill(pid, "SIGKILL");
      }
    }
  } catch {
    // Process may already have exited.
  }
}

async function removeDirWithRetry(dir, retries = 8) {
  for (let i = 0; i < retries; i++) {
    try {
      if (fs.existsSync(dir)) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
      return true;
    } catch {
      await new Promise((r) => setTimeout(r, 250));
    }
  }
  return false;
}

function cleanupAllSync() {
  for (const child of activeChildren) {
    killProcessTree(child.pid);
  }
  activeChildren.clear();
  for (const dir of activeTempDirs) {
    try {
      if (fs.existsSync(dir)) fs.rmSync(dir, { recursive: true, force: true });
    } catch {
      // Best effort on synchronous signal exit.
    }
  }
  activeTempDirs.clear();
}

process.on("SIGINT", () => {
  cleanupAllSync();
  process.exit(130);
});
process.on("SIGTERM", () => {
  cleanupAllSync();
  process.exit(143);
});

// Minimal local SOCKS5 TCP-only stub on 127.0.0.1:0 (never dials any external host).
// Accepts SOCKS5 no-auth greeting, refuses UDP ASSOCIATE (0x07 command not supported)
// and refuses CONNECT (0x05 connection refused) to mirror a non-UDP proxy for WebRTC tcp_only.
function startLocalTcpOnlySocks5Stub() {
  const sockets = new Set();
  const server = net.createServer((sock) => {
    sockets.add(sock);
    sock.on("close", () => sockets.delete(sock));
    sock.on("error", () => {});
    let stage = 0;
    let buf = Buffer.alloc(0);
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (stage === 0) {
        if (buf.length < 2) return;
        const nMethods = buf[1];
        if (buf.length < 2 + nMethods) return;
        const ver = buf[0];
        buf = buf.subarray(2 + nMethods);
        if (ver !== 0x05) {
          sock.destroy();
          return;
        }
        stage = 1;
        sock.write(Buffer.from([0x05, 0x00]));
      }
      if (stage === 1 && buf.length >= 4) {
        const cmd = buf[1];
        // 0x03 = UDP ASSOCIATE -> 0x07 (Command not supported); others -> 0x05 (Connection refused)
        const rep = cmd === 0x03 ? 0x07 : 0x05;
        sock.end(Buffer.from([0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0]));
        stage = 2;
      }
    });
  });
  return new Promise((resolve, reject) => {
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({
        port: addr.port,
        close: () =>
          new Promise((r) => {
            for (const s of sockets) s.destroy();
            sockets.clear();
            server.close(() => r());
          }),
      });
    });
  });
}

function buildWebrtcProbeHtml(token) {
  return `<!doctype html>
<meta charset="utf-8">
<title>WebRTC Invalid STUN Parity Probe</title>
<script>
(async () => {
  const TOKEN = ${JSON.stringify(token)};
  const rand = (Math.random().toString(36).slice(2, 10) || "abparity").replace(/[^a-z0-9]/g, "a");
  const stunUrl = "stun:" + rand + "x.invalid:3478";
  const candidates = [];
  const errors = [];
  let error = null;
  let finalState = "unknown";
  let sdpCandCount = 0;
  let sdpSrflxCount = 0;
  let sdpHostCount = 0;
  const startedAt = performance.now();

  function isPrivateIpv4(addr) {
    if (!addr || addr.endsWith(".local")) return false;
    const m = /^(\\d+)\\.(\\d+)\\.(\\d+)\\.(\\d+)$/.exec(addr);
    if (!m) return false;
    const [a, b] = [Number(m[1]), Number(m[2])];
    return a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || a === 127 || (a === 169 && b === 254);
  }

  let pc = null;
  try {
    pc = new RTCPeerConnection({ iceServers: [{ urls: stunUrl }] });
    pc.createDataChannel("p");
    await new Promise((resolve) => {
      let settled = false;
      const done = () => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve();
      };
      const timer = setTimeout(done, 3500);
      pc.onicecandidate = (ev) => {
        if (!ev.candidate || !ev.candidate.candidate) {
          done();
          return;
        }
        const raw = ev.candidate.candidate;
        const typeMatch = /\\btyp\\s+(\\S+)/.exec(raw);
        const type = typeMatch ? typeMatch[1] : (ev.candidate.type || "unknown");
        const parts = raw.split(" ");
        const address = ev.candidate.address || parts[4] || "";
        const port = ev.candidate.port || Number(parts[5]) || 0;
        candidates.push({
          raw,
          type,
          address,
          port,
          isMdns: address.endsWith(".local"),
          isPrivateIp: isPrivateIpv4(address),
        });
      };
      pc.onicecandidateerror = (ev) => {
        errors.push({
          errorCode: ev.errorCode ?? null,
          url: ev.url ?? null,
          address: ev.address ?? null,
          port: ev.port ?? null,
        });
      };
      pc.onicegatheringstatechange = () => {
        if (pc.iceGatheringState === "complete") done();
      };
      pc.createOffer()
        .then((offer) => pc.setLocalDescription(offer))
        .catch((e) => {
          error = String(e && e.message ? e.message : e);
          done();
        });
    });

    finalState = pc.iceGatheringState;
    const sdp = pc.localDescription?.sdp || "";
    const sdpLines = sdp.split(/\\r?\\n/).filter((l) => l.startsWith("a=candidate:"));
    sdpCandCount = sdpLines.length;
    sdpSrflxCount = sdpLines.filter((l) => /\\btyp\\s+srflx\\b/.test(l)).length;
    sdpHostCount = sdpLines.filter((l) => /\\btyp\\s+host\\b/.test(l)).length;
  } catch (e) {
    error = String(e && e.message ? e.message : e);
  } finally {
    try { if (pc) pc.close(); } catch {}
  }

  const oniceCandCount = candidates.length;
  const srflxCount = candidates.filter((c) => c.type === "srflx").length;
  const hostCount = candidates.filter((c) => c.type === "host").length;
  const privateIpCount = candidates.filter((c) => c.isPrivateIp).length;
  const report = {
    stunUrl,
    elapsedMs: Math.round(performance.now() - startedAt),
    finalState,
    error,
    oniceCandCount,
    srflxCount,
    hostCount,
    privateIpCount,
    sdpCandCount,
    sdpSrflxCount,
    sdpHostCount,
    sdpMismatch: sdpCandCount !== oniceCandCount || sdpSrflxCount !== srflxCount,
    errorCount: errors.length,
    errorCodes: errors.map((e) => e.errorCode),
    candidates,
  };
  await fetch("/report?token=" + encodeURIComponent(TOKEN), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(report),
  });
})();
</script>`;
}

function buildMediaPermHtml(token) {
  return `<!doctype html>
<meta charset="utf-8">
<title>MediaDevices Permission Probe</title>
<script>
(async () => {
  const TOKEN = ${JSON.stringify(token)};
  let gumError = null;
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    stream.getTracks().forEach((t) => t.stop());
  } catch (e) {
    gumError = String(e && e.name ? e.name + ": " + e.message : e);
  }
  const list = await navigator.mediaDevices.enumerateDevices();
  const counts = { audioinput: 0, audiooutput: 0, videoinput: 0 };
  const idLens = [];
  let hasDefault = false;
  let hasCommunications = false;
  const labels = [];
  const groups = new Set();
  let syntheticPlaceholderCount = 0;
  const synthRe = /\\b(?:fake|placeholder|dummy|mock|test[-_\\s]?device|synthetic)\\b/i;
  for (const d of list) {
    if (d.kind in counts) counts[d.kind]++;
    const id = d.deviceId || "";
    if (id.length > 0) idLens.push(id.length);
    if (id === "default") hasDefault = true;
    if (id === "communications") hasCommunications = true;
    if (d.label) labels.push(d.label);
    if (d.groupId) groups.add(d.groupId);
    if (synthRe.test(id) || synthRe.test(d.groupId || "") || synthRe.test(d.label || "")) {
      syntheticPlaceholderCount++;
    }
  }
  const report = {
    gumError,
    count: list.length,
    counts,
    shortestDeviceIdLen: idLens.length ? Math.min(...idLens) : 0,
    maxDeviceIdLen: idLens.length ? Math.max(...idLens) : 0,
    hasDefault,
    hasCommunications,
    uniqueGroupIds: groups.size,
    syntheticPlaceholderCount,
    labels,
  };
  await fetch("/report?token=" + encodeURIComponent(TOKEN), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(report),
  });
})();
</script>`;
}

function buildProbeHtml(token) {
  const fontsJson = JSON.stringify(PROBE_FONTS);
  const emojisJson = JSON.stringify(PROBE_EMOJIS);
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>AntiBot Parity Probe</title>
<style>
  html, body { margin: 0; padding: 0; background: #111; color: #eee; font: 13px monospace; }
  #ro-box { position: fixed; left: 0; top: 0; width: 100px; height: 100px; box-sizing: border-box; margin: 0; padding: 0; border: 0; pointer-events: none; opacity: 0.01; }
</style>
</head>
<body>
<div id="ro-box"></div>
<pre id="status">running probes...</pre>
<script>
(async () => {
  const TOKEN = ${JSON.stringify(token)};
  const PROBE_FONTS = ${fontsJson};
  const PROBE_EMOJIS = ${emojisJson};

  // Trigger speech voice catalog loading early so voices are ready when probed.
  try { window.speechSynthesis?.getVoices(); } catch {}

  function withTimeout(promise, ms, fallbackValue) {
    let t = null;
    return Promise.race([
      Promise.resolve(promise),
      new Promise((resolve) => {
        t = setTimeout(() => resolve(fallbackValue), ms);
      }),
    ]).finally(() => { if (t !== null) clearTimeout(t); });
  }

  async function sha256Hex(bufferOrString) {
    const bytes = typeof bufferOrString === "string"
      ? new TextEncoder().encode(bufferOrString)
      : (bufferOrString instanceof Uint8Array ? bufferOrString : new Uint8Array(bufferOrString));
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
  }

  // 1. WebGPU probe (surface-v1 Wn/jn/zn)
  async function probeWebGPU() {
    const res = {
      hasNavigatorGpu: Boolean(navigator.gpu),
      isSecureContext: Boolean(window.isSecureContext),
      adapterPresent: false,
      info: null,
      featuresCount: 0,
      features: [],
      limitsCount: 0,
      limits: {},
      computeSubgroup: {
        supported: false,
        observedOr: null,
        observedMax: null,
        error: null,
      },
      error: null,
    };
    if (!navigator.gpu) return res;
    try {
      let adapter = null;
      for (let attempt = 0; attempt < 2 && !adapter; attempt++) {
        if (attempt > 0) await new Promise((r) => setTimeout(r, 400));
        adapter = await withTimeout(navigator.gpu.requestAdapter(), 4000, null);
      }
      if (!adapter) return res;
      res.adapterPresent = true;
      const info = adapter.info || null;
      if (info) {
        res.info = {
          vendor: info.vendor ?? null,
          architecture: info.architecture ?? null,
          device: info.device ?? null,
          description: info.description ?? null,
          subgroupMinSize: info.subgroupMinSize ?? null,
          subgroupMaxSize: info.subgroupMaxSize ?? null,
        };
      }
      res.features = [...adapter.features].sort();
      res.featuresCount = res.features.length;

      const lim = {};
      for (const k in adapter.limits) {
        const v = adapter.limits[k];
        if (typeof v === "number" || typeof v === "string" || typeof v === "boolean") {
          lim[k] = v;
        }
      }
      res.limits = lim;
      res.limitsCount = Object.keys(lim).length;

      if (adapter.features.has("subgroups")) {
        res.computeSubgroup.supported = true;
        let device = null;
        try {
          const run = (async () => {
            device = await adapter.requestDevice({ requiredFeatures: ["subgroups"] });
            const wgsl = \`
              enable subgroups;
              @group(0) @binding(0) var<storage, read_write> out: array<atomic<u32>, 2>;
              @compute @workgroup_size(64)
              fn main(@builtin(subgroup_size) s: u32) {
                atomicOr(&out[0], s);
                atomicMax(&out[1], s);
              }
            \`;
            const mod = device.createShaderModule({ code: wgsl });
            const pipe = device.createComputePipeline({
              layout: "auto",
              compute: { module: mod, entryPoint: "main" },
            });
            const outBuf = device.createBuffer({
              size: 8,
              usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC,
            });
            const readBuf = device.createBuffer({
              size: 8,
              usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ,
            });
            const bg = device.createBindGroup({
              layout: pipe.getBindGroupLayout(0),
              entries: [{ binding: 0, resource: { buffer: outBuf } }],
            });
            const enc = device.createCommandEncoder();
            const pass = enc.beginComputePass();
            pass.setPipeline(pipe);
            pass.setBindGroup(0, bg);
            pass.dispatchWorkgroups(1);
            pass.end();
            enc.copyBufferToBuffer(outBuf, 0, readBuf, 0, 8);
            device.queue.submit([enc.finish()]);
            await readBuf.mapAsync(GPUMapMode.READ);
            const arr = new Uint32Array(readBuf.getMappedRange().slice(0));
            readBuf.unmap();
            outBuf.destroy();
            readBuf.destroy();
            return { observedOr: arr[0], observedMax: arr[1], error: null };
          })();
          const out = await withTimeout(run, 5000, {
            observedOr: null,
            observedMax: null,
            error: "timeout",
          });
          Object.assign(res.computeSubgroup, out);
        } catch (e) {
          res.computeSubgroup.error = String(e && e.message ? e.message : e);
        } finally {
          try { if (device) device.destroy(); } catch {}
        }
      }
    } catch (e) {
      res.error = String(e && e.message ? e.message : e);
    }
    return res;
  }

  // 2. WebGL probe (surface-v1 Ln)
  function probeWebGL() {
    function inspect(kind) {
      const c = document.createElement("canvas");
      const gl = c.getContext(kind);
      if (!gl) return { available: false };
      const dbgInfo = gl.getExtension("WEBGL_debug_renderer_info");
      const unmaskedVendor = dbgInfo ? gl.getParameter(dbgInfo.UNMASKED_VENDOR_WEBGL) : null;
      const unmaskedRenderer = dbgInfo ? gl.getParameter(dbgInfo.UNMASKED_RENDERER_WEBGL) : null;
      const maskedVendor = gl.getParameter(gl.VENDOR);
      const maskedRenderer = gl.getParameter(gl.RENDERER);
      const maxTextureSize = gl.getParameter(gl.MAX_TEXTURE_SIZE);
      const exts = (gl.getSupportedExtensions() || []).slice().sort();

      let nullExts = [];
      for (const name of exts) {
        try {
          if (!gl.getExtension(name)) nullExts.push(name);
        } catch {
          nullExts.push(name);
        }
      }

      let translatedPrefix = null;
      let translatedBackend = "none";
      const dbgShaders = gl.getExtension("WEBGL_debug_shaders");
      if (dbgShaders) {
        const fs = gl.createShader(gl.FRAGMENT_SHADER);
        gl.shaderSource(fs, "precision mediump float; void main() { gl_FragColor = vec4(1.0, 0.5, 0.25, 1.0); }");
        gl.compileShader(fs);
        const src = dbgShaders.getTranslatedShaderSource(fs) || "";
        translatedPrefix = src.slice(0, 140).replace(/\\r?\\n/g, " \\\\n ");
        if (!src) {
          translatedBackend = "empty";
        } else if (src.includes("metal_stdlib") || src.includes("ANGLE_metal")) {
          translatedBackend = "Metal";
        } else if (src.includes("SV_Target") || src.includes("float4") || src.includes("dx_") || src.includes("// GLSL")) {
          translatedBackend = "HLSL";
        } else if (src.includes("#version")) {
          translatedBackend = "GLSL";
        } else {
          translatedBackend = "other";
        }
      }

      return {
        available: true,
        unmaskedVendor,
        unmaskedRenderer,
        maskedVendor,
        maskedRenderer,
        maxTextureSize,
        extensionCount: exts.length,
        nullExtensionCount: nullExts.length,
        nullExtensions: nullExts,
        translatedBackend,
        translatedPrefix,
      };
    }
    return {
      webgl1: inspect("webgl"),
      webgl2: inspect("webgl2"),
    };
  }

  // 3. OS / UA-CH / Emoji / Fonts probe (surface-v1 En/Hn/Sn/Vn)
  async function probeOsFontsEmoji() {
    let highEntropy = null;
    let brands = null;
    let mobile = null;
    let chPlatform = null;
    if (navigator.userAgentData) {
      brands = navigator.userAgentData.brands;
      mobile = navigator.userAgentData.mobile;
      chPlatform = navigator.userAgentData.platform;
      try {
        highEntropy = await navigator.userAgentData.getHighEntropyValues([
          "fullVersionList",
          "uaFullVersion",
          "platformVersion",
          "architecture",
          "bitness",
          "model",
          "wow64",
        ]);
      } catch (e) {
        highEntropy = { error: String(e) };
      }
    }

    // Fetch /ch-echo so server captures subresource Client Hints headers too.
    let chEcho = null;
    try {
      const r = await fetch("/ch-echo?token=" + encodeURIComponent(TOKEN), { cache: "no-store" });
      chEcho = await r.json();
    } catch (e) {
      chEcho = { error: String(e) };
    }

    // Segoe UI Emoji (🥱 🥲 🫠 🫨) pixel hash & color bitmask
    const emojiDetails = [];
    const combinedChunks = [];
    let colorBitmask = 0;
    for (let i = 0; i < PROBE_EMOJIS.length; i++) {
      const ch = PROBE_EMOJIS[i];
      const c = document.createElement("canvas");
      c.width = 80;
      c.height = 80;
      const ctx = c.getContext("2d", { willReadFrequently: true });
      ctx.clearRect(0, 0, 80, 80);
      ctx.textBaseline = "top";
      ctx.font = '64px "Segoe UI Emoji"';
      ctx.fillStyle = "#000000";
      ctx.fillText(ch, 4, 4);
      const data = ctx.getImageData(0, 0, 80, 80).data;
      let nonZero = 0;
      let colorPx = 0;
      for (let p = 0; p < data.length; p += 4) {
        const r = data[p], g = data[p + 1], b = data[p + 2], a = data[p + 3];
        if (a > 0) {
          nonZero++;
          if (r !== g || g !== b) colorPx++;
        }
      }
      if (colorPx > 0) colorBitmask |= (1 << i);
      const hash = (await sha256Hex(data)).slice(0, 16);
      combinedChunks.push(data);
      emojiDetails.push({ emoji: ch, nonZero, colorPx, hash });
    }
    const combinedBytes = new Uint8Array(combinedChunks.reduce((s, a) => s + a.length, 0));
    let off = 0;
    for (const chunk of combinedChunks) {
      combinedBytes.set(chunk, off);
      off += chunk.length;
    }
    const emojiCombinedHash = (await sha256Hex(combinedBytes)).slice(0, 16);

    // 25 Win10/Win11 fonts: canvas width + FontFace local(...) detection
    const sample = "mmmmmmmmmmlliMWQ012345";
    const fc = document.createElement("canvas");
    const fctx = fc.getContext("2d");
    const bases = {};
    for (const generic of ["monospace", "sans-serif", "serif"]) {
      fctx.font = "72px " + generic;
      bases[generic] = fctx.measureText(sample).width;
    }
    const fonts = [];
    for (let i = 0; i < PROBE_FONTS.length; i++) {
      const name = PROBE_FONTS[i];
      const widths = {};
      let canvasDetected = false;
      for (const generic of ["monospace", "sans-serif", "serif"]) {
        fctx.font = '72px "' + name + '", ' + generic;
        const w = fctx.measureText(sample).width;
        widths[generic] = Number(w.toFixed(3));
        if (Math.abs(w - bases[generic]) > 0.01) canvasDetected = true;
      }
      let fontFaceLocal = false;
      try {
        const ff = new FontFace("ab_local_" + i, 'local("' + name + '")');
        const loaded = await withTimeout(
          ff.load().then(() => true).catch(() => false),
          1200,
          false,
        );
        fontFaceLocal = Boolean(loaded);
      } catch {
        fontFaceLocal = false;
      }
      fonts.push({
        name,
        monoWidth: widths.monospace,
        canvasDetected,
        fontFaceLocal,
      });
    }

    return {
      userAgent: navigator.userAgent,
      platform: navigator.platform,
      language: navigator.language,
      languages: [...(navigator.languages || [])],
      uaData: { brands, mobile, platform: chPlatform, highEntropy },
      chEcho,
      emoji: {
        combinedHash: emojiCombinedHash,
        colorBitmask,
        items: emojiDetails,
      },
      fontsBaselines: {
        monospace: Number(bases.monospace.toFixed(3)),
        sansSerif: Number(bases["sans-serif"].toFixed(3)),
        serif: Number(bases.serif.toFixed(3)),
      },
      fonts,
    };
  }

  // 4. Timezone / lastModified probe (surface-v1 rn().lz)
  function probeTimezone() {
    const resolvedTz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    const tzOffsetMin = new Date().getTimezoneOffset();
    const doc = document.implementation.createHTMLDocument("");
    const lastModified = doc.lastModified;
    const nowUtcMs = Date.now();
    let impliedOffsetMin = null;
    let driftMin = null;
    const m = /^(\\d{2})\\/(\\d{2})\\/(\\d{4}) (\\d{2}):(\\d{2}):(\\d{2})$/.exec(lastModified);
    if (m) {
      const [, mm, dd, yyyy, HH, MM, SS] = m.map(Number);
      const lmAsUtcMs = Date.UTC(yyyy, mm - 1, dd, HH, MM, SS);
      // JS getTimezoneOffset() sign convention: UTC - local (e.g. UTC+7 => -420)
      impliedOffsetMin = Math.round((nowUtcMs - lmAsUtcMs) / 60000);
      driftMin = impliedOffsetMin - tzOffsetMin;
    }
    return {
      timeZone: resolvedTz,
      timezoneOffsetMin: tzOffsetMin,
      lastModified,
      impliedOffsetMin,
      driftMin,
    };
  }

  // 5. Display / monfp / ResizeObserver probe (surface-v1 Un)
  async function probeDisplay() {
    const el = document.getElementById("ro-box");
    const roResult = await withTimeout(
      new Promise((resolve) => {
        try {
          const ro = new ResizeObserver((entries) => {
            ro.disconnect();
            const entry = entries[0];
            const dpcb = entry?.devicePixelContentBoxSize?.[0] || null;
            resolve({
              inlineSize: dpcb ? dpcb.inlineSize : null,
              blockSize: dpcb ? dpcb.blockSize : null,
              observedDpr: dpcb ? Number((dpcb.inlineSize / 100).toFixed(4)) : null,
            });
          });
          ro.observe(el, { box: "device-pixel-content-box" });
        } catch (e) {
          resolve({ inlineSize: null, blockSize: null, observedDpr: null, error: String(e) });
        }
      }),
      1500,
      { inlineSize: null, blockSize: null, observedDpr: null, error: "timeout" },
    );
    const dpr = window.devicePixelRatio;
    return {
      screen: {
        width: screen.width,
        height: screen.height,
        availWidth: screen.availWidth,
        availHeight: screen.availHeight,
        availTop: screen.availTop,
        availLeft: screen.availLeft,
        colorDepth: screen.colorDepth,
        pixelDepth: screen.pixelDepth,
      },
      window: {
        outerWidth: window.outerWidth,
        outerHeight: window.outerHeight,
        innerWidth: window.innerWidth,
        innerHeight: window.innerHeight,
        screenX: window.screenX,
        screenY: window.screenY,
        devicePixelRatio: dpr,
      },
      invariants: {
        outerWidthLeAvail: window.outerWidth <= screen.availWidth,
        outerHeightLeAvail: window.outerHeight <= screen.availHeight,
        innerWidthLeOuter: window.innerWidth <= window.outerWidth,
        innerHeightLeOuter: window.innerHeight <= window.outerHeight,
      },
      resizeObserver: {
        ...roResult,
        ratioDiffFromJsDpr:
          roResult.observedDpr !== null ? Number((roResult.observedDpr - dpr).toFixed(4)) : null,
      },
    };
  }

  // 6. Media / Speech / Storage / EME / AI / Automation probe
  async function probeMediaSpeechStorageEmeAi() {
    // MediaDevices without permission (surface-v1 Dn -> sp.md ungranted baseline)
    let mediaDevices = { supported: Boolean(navigator.mediaDevices?.enumerateDevices), error: null };
    if (navigator.mediaDevices?.enumerateDevices) {
      try {
        const list = await withTimeout(navigator.mediaDevices.enumerateDevices(), 2000, []);
        const counts = { audioinput: 0, audiooutput: 0, videoinput: 0 };
        const idLengths = [];
        let hasDefault = false;
        let hasCommunications = false;
        let nonEmptyLabels = 0;
        let syntheticPlaceholderCount = 0;
        const synthRe = /\\b(?:fake|placeholder|dummy|mock|test[-_\\s]?device|synthetic)\\b/i;
        const groups = new Set();
        for (const d of list) {
          if (d.kind in counts) counts[d.kind]++;
          const id = d.deviceId || "";
          idLengths.push(id.length);
          if (id === "default") hasDefault = true;
          if (id === "communications") hasCommunications = true;
          if (d.label) nonEmptyLabels++;
          if (d.groupId) groups.add(d.groupId);
          if (synthRe.test(id) || synthRe.test(d.groupId || "") || synthRe.test(d.label || "")) {
            syntheticPlaceholderCount++;
          }
        }
        const nonEmptyIdLens = idLengths.filter((n) => n > 0);
        mediaDevices = {
          supported: true,
          count: list.length,
          counts,
          shortestDeviceIdLen: idLengths.length ? Math.min(...idLengths) : null,
          shortestNonEmptyDeviceIdLen: nonEmptyIdLens.length ? Math.min(...nonEmptyIdLens) : null,
          maxDeviceIdLen: idLengths.length ? Math.max(...idLengths) : null,
          hasDefault,
          hasCommunications,
          nonEmptyLabels,
          uniqueGroupIds: groups.size,
          syntheticPlaceholderCount,
        };
      } catch (e) {
        mediaDevices.error = String(e);
      }
    }

    // SpeechSynthesis (surface-v1 En/Yn) — allow brief settle for async SAPI + Google voices
    let speech = { supported: Boolean(window.speechSynthesis), count: 0 };
    if (window.speechSynthesis) {
      let voices = speechSynthesis.getVoices();
      if (!voices || voices.length === 0) {
        await withTimeout(
          new Promise((resolve) => {
            const onChange = () => {
              const v = speechSynthesis.getVoices();
              if (v && v.length > 0) {
                speechSynthesis.removeEventListener("voiceschanged", onChange);
                resolve();
              }
            };
            speechSynthesis.addEventListener("voiceschanged", onChange);
            setTimeout(() => {
              speechSynthesis.removeEventListener("voiceschanged", onChange);
              resolve();
            }, 1200);
          }),
          1400,
          null,
        );
      }
      await new Promise((r) => setTimeout(r, 300));
      voices = speechSynthesis.getVoices() || [];
      const defaults = [];
      let localCount = 0;
      let remoteCount = 0;
      let hasMicrosoftVoice = false;
      const seenNames = new Set();
      let duplicateVoiceCount = 0;
      voices.forEach((v, idx) => {
        if (v.default) defaults.push(idx);
        if (v.localService) localCount++;
        else remoteCount++;
        if (typeof v.name === "string") {
          if (v.name.startsWith("Microsoft ")) hasMicrosoftVoice = true;
          if (seenNames.has(v.name)) duplicateVoiceCount++;
          else seenNames.add(v.name);
        }
      });
      const v0 = voices[0] || null;
      speech = {
        supported: true,
        count: voices.length,
        index0: v0
          ? { name: v0.name, lang: v0.lang, localService: v0.localService, default: v0.default }
          : null,
        defaultCount: defaults.length,
        defaultIndices: defaults,
        localCount,
        remoteCount,
        hasMicrosoftVoice,
        duplicateVoiceCount,
      };
    }

    // Storage estimate
    let storage = { supported: Boolean(navigator.storage?.estimate) };
    if (navigator.storage?.estimate) {
      try {
        const est = await withTimeout(navigator.storage.estimate(), 2000, null);
        storage = {
          supported: true,
          quota: est?.quota ?? null,
          usage: est?.usage ?? null,
          quotaGiB: typeof est?.quota === "number" ? Number((est.quota / 1073741824).toFixed(3)) : null,
        };
      } catch (e) {
        storage.error = String(e);
      }
    }

    // EME Widevine (surface-v1 Zn)
    let widevine = { supported: false, keySystem: null, error: null };
    if (navigator.requestMediaKeySystemAccess) {
      const configs = [
        {
          initDataTypes: ["cenc"],
          audioCapabilities: [{ contentType: 'audio/mp4; codecs="mp4a.40.2"' }],
          videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }],
        },
        {
          initDataTypes: ["webm"],
          audioCapabilities: [{ contentType: 'audio/webm; codecs="opus"' }],
          videoCapabilities: [{ contentType: 'video/webm; codecs="vp09.00.10.08"' }],
        },
      ];
      try {
        const access = await withTimeout(
          navigator.requestMediaKeySystemAccess("com.widevine.alpha", configs),
          3000,
          "timeout",
        );
        if (access === "timeout") {
          widevine.error = "timeout";
        } else if (access) {
          widevine.supported = true;
          widevine.keySystem = access.keySystem;
        }
      } catch (e) {
        widevine.error = (e && e.name ? e.name + ": " : "") + String(e && e.message ? e.message : e);
      }
    } else {
      widevine.error = "no requestMediaKeySystemAccess";
    }

    // Chrome Built-in AI (surface-v1 Kn -> sp.ai)
    async function probeBuiltInAi(globalName) {
      const present = globalName in self && self[globalName] != null;
      const obj = present ? self[globalName] : null;
      const hasAvailability = Boolean(obj && typeof obj.availability === "function");
      let availability = null;
      let error = null;
      if (hasAvailability) {
        try {
          availability = await withTimeout(obj.availability(), 2000, "timeout");
        } catch (e) {
          error = String(e && e.message ? e.message : e);
        }
      }
      return { present, hasAvailability, availability, error };
    }
    const ai = {
      LanguageDetector: await probeBuiltInAi("LanguageDetector"),
      LanguageModel: await probeBuiltInAi("LanguageModel"),
    };

    // queryCommandSupported('PasteAsHuman'), chrome.runtime, navigator.webdriver
    let pasteAsHuman = null;
    try {
      pasteAsHuman = document.queryCommandSupported("PasteAsHuman");
    } catch (e) {
      pasteAsHuman = "error:" + String(e);
    }

    const chromeKeys = window.chrome ? Object.keys(window.chrome).sort() : null;
    const chromeRuntimeKeys = window.chrome?.runtime ? Object.keys(window.chrome.runtime).sort() : null;

    return {
      mediaDevices,
      speech,
      storage,
      widevine,
      ai,
      pasteAsHuman,
      chromeKeys,
      chromeRuntimeKeys,
      webdriver: navigator.webdriver,
    };
  }

  // 7. hwfp / canvasfp / aint probe
  async function probeHwCanvasAudio() {
    // 21 IEEE-754 Math.* operations (fpu21 libm fingerprint)
    const fpuCases = [
      ["sin", Math.sin(1e22)],
      ["cos", Math.cos(1e22)],
      ["tan", Math.tan(-1e300)],
      ["asin", Math.asin(0.12345678901234567)],
      ["acos", Math.acos(0.12345678901234567)],
      ["atan", Math.atan(2.345678901234567)],
      ["atan2", Math.atan2(1.23456789, 9.87654321)],
      ["sinh", Math.sinh(1.5)],
      ["cosh", Math.cosh(1.5)],
      ["tanh", Math.tanh(0.5)],
      ["asinh", Math.asinh(1.5)],
      ["acosh", Math.acosh(1.5)],
      ["atanh", Math.atanh(0.5)],
      ["exp", Math.exp(1.23456789)],
      ["expm1", Math.expm1(1e-10)],
      ["log", Math.log(1.23456789)],
      ["log1p", Math.log1p(1e-10)],
      ["log2", Math.log2(1.23456789)],
      ["log10", Math.log10(1.23456789)],
      ["cbrt", Math.cbrt(100)],
      ["hypot", Math.hypot(1e154, 1e154)],
    ];
    const dv = new DataView(new ArrayBuffer(8));
    const lines = fpuCases.map(([name, val]) => {
      dv.setFloat64(0, val, false);
      const hi = dv.getUint32(0, false).toString(16).padStart(8, "0");
      const lo = dv.getUint32(4, false).toString(16).padStart(8, "0");
      return name + "=" + hi + lo;
    });
    const fpu21Hash = (await sha256Hex(lines.join("\\n"))).slice(0, 16);

    // Deterministic canvasfp: geometry+Arial (noise/rendering check) + generic monospace (locale check)
    const cc = document.createElement("canvas");
    cc.width = 280;
    cc.height = 60;
    const cctx = cc.getContext("2d", { willReadFrequently: true });
    const grad = cctx.createLinearGradient(0, 0, 280, 0);
    grad.addColorStop(0, "#123456");
    grad.addColorStop(0.5, "#654321");
    grad.addColorStop(1, "#abcdef");
    cctx.fillStyle = grad;
    cctx.fillRect(0, 0, 280, 60);
    cctx.fillStyle = "rgba(255, 128, 0, 0.75)";
    cctx.beginPath();
    cctx.arc(40, 30, 20, 0, Math.PI * 2);
    cctx.fill();
    cctx.fillStyle = "#ffffff";
    cctx.font = "18px Arial";
    cctx.fillText("AntiBot-Parity-159", 72, 26);
    const canvasGeometryHash = (await sha256Hex(cctx.getImageData(0, 0, 280, 60).data)).slice(0, 16);
    cctx.font = "14px monospace";
    cctx.fillText("0123456789@#%", 72, 48);
    const canvasHash = (await sha256Hex(cctx.getImageData(0, 0, 280, 60).data)).slice(0, 16);

    // Deterministic OfflineAudioContext (aint) hash
    let audioHash = null;
    let audioSum = null;
    try {
      const OAC = window.OfflineAudioContext || window.webkitOfflineAudioContext;
      if (OAC) {
        const oac = new OAC(1, 4500, 44100);
        const osc = oac.createOscillator();
        osc.type = "triangle";
        osc.frequency.setValueAtTime(10000, 0);
        const comp = oac.createDynamicsCompressor();
        comp.threshold.setValueAtTime(-50, 0);
        comp.knee.setValueAtTime(40, 0);
        comp.ratio.setValueAtTime(12, 0);
        comp.attack.setValueAtTime(0, 0);
        comp.release.setValueAtTime(0.25, 0);
        osc.connect(comp);
        comp.connect(oac.destination);
        osc.start(0);
        const buf = await withTimeout(oac.startRendering(), 3000, null);
        if (buf) {
          const ch = buf.getChannelData(0);
          let sum = 0;
          for (let i = 4000; i < 4500; i++) sum += Math.abs(ch[i]);
          audioSum = Number(sum.toFixed(7));
          audioHash = (await sha256Hex(new Uint8Array(ch.buffer, 4000 * 4, 500 * 4))).slice(0, 16);
        }
      }
    } catch (e) {
      audioHash = "error:" + String(e);
    }

    return {
      hardwareConcurrency: navigator.hardwareConcurrency,
      deviceMemory: navigator.deviceMemory ?? null,
      maxTouchPoints: navigator.maxTouchPoints,
      fpu21Hash,
      canvasGeometryHash,
      canvasHash,
      audioHash,
      audioSum,
    };
  }

  const report = {
    webgpu: await probeWebGPU(),
    webgl: probeWebGL(),
    osFontsEmoji: await probeOsFontsEmoji(),
    timezone: probeTimezone(),
    display: await probeDisplay(),
    mediaEtc: await probeMediaSpeechStorageEmeAi(),
    hwCanvasAudio: await probeHwCanvasAudio(),
  };

  document.getElementById("status").textContent = "done, posting report...";
  await fetch("/report?token=" + encodeURIComponent(TOKEN), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(report),
  });
  document.getElementById("status").textContent = "reported OK";
})();
</script>
</body>
</html>`;
}

function startLocalServer() {
  const sessions = new Map();
  const server = http.createServer((req, res) => {
    const u = new URL(req.url || "/", "http://127.0.0.1");
    const token = u.searchParams.get("token") || "";
    const sess = sessions.get(token);

    if (u.pathname === "/start") {
      if (sess) sess.startHeaders = { ...req.headers };
      res.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
        "Accept-CH": ACCEPT_CH_VALUE,
        "Critical-CH": CRITICAL_CH_VALUE,
      });
      res.end(
        `<!doctype html><meta charset="utf-8"><script>location.replace(${JSON.stringify(
          `/probe?token=${encodeURIComponent(token)}`,
        )});</script>`,
      );
      return;
    }

    if (u.pathname === "/probe") {
      if (sess) sess.navHeaders = { ...req.headers };
      res.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
        "Accept-CH": ACCEPT_CH_VALUE,
        "Critical-CH": CRITICAL_CH_VALUE,
      });
      res.end(buildProbeHtml(token));
      return;
    }

    if (u.pathname === "/media-perm") {
      res.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
      });
      res.end(buildMediaPermHtml(token));
      return;
    }

    if (u.pathname === "/webrtc-probe") {
      res.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
      });
      res.end(buildWebrtcProbeHtml(token));
      return;
    }

    if (u.pathname === "/ch-echo") {
      const captured = { ...req.headers };
      if (sess) sess.fetchHeaders = captured;
      res.writeHead(200, {
        "Content-Type": "application/json; charset=utf-8",
        "Cache-Control": "no-store",
      });
      res.end(JSON.stringify(captured));
      return;
    }

    if (u.pathname === "/report" && req.method === "POST") {
      let body = "";
      req.setEncoding("utf8");
      req.on("data", (chunk) => {
        body += chunk;
      });
      req.on("end", () => {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end('{"ok":true}');
        if (sess && !sess.done) {
          sess.done = true;
          try {
            const parsed = JSON.parse(body);
            sess.resolve({
              httpHeaders: {
                start: pickChHeaders(sess.startHeaders || {}),
                nav: pickChHeaders(sess.navHeaders || {}),
                fetch: pickChHeaders(sess.fetchHeaders || {}),
              },
              ...parsed,
            });
          } catch (e) {
            sess.reject(e);
          }
        }
      });
      return;
    }

    res.writeHead(404);
    res.end("not found");
  });

  return new Promise((resolve, reject) => {
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({
        server,
        port: addr.port,
        registerSession(token) {
          let resFn, rejFn;
          const promise = new Promise((r, j) => {
            resFn = r;
            rejFn = j;
          });
          sessions.set(token, {
            done: false,
            resolve: resFn,
            reject: rejFn,
            startHeaders: null,
            navHeaders: null,
            fetchHeaders: null,
          });
          return {
            promise,
            cleanup: () => sessions.delete(token),
          };
        },
      });
    });
  });
}

function pickChHeaders(h) {
  const keys = [
    "user-agent",
    "accept-language",
    "dpr",
    "sec-ch-dpr",
    "device-memory",
    "viewport-width",
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "sec-ch-ua-platform-version",
    "sec-ch-ua-full-version-list",
    "sec-ch-ua-arch",
    "sec-ch-ua-bitness",
    "sec-ch-ua-model",
    "sec-ch-ua-wow64",
  ];
  const out = {};
  for (const k of keys) {
    if (k in h) out[k] = h[k];
  }
  return out;
}

function buildTargetSpecs(opts) {
  const loadFp = (name) =>
    JSON.parse(fs.readFileSync(path.join(FINGERPRINTS_DIR, `${name}.json`), "utf8"));

  // Target A: User's exact Profile 1 copied and run through launcher's start_browser transforms
  // without ever touching the user's file.
  const prepareProfile1 = () => {
    const raw = JSON.parse(fs.readFileSync(opts.profile1, "utf8"));
    const id = raw?._meta?.id || "profile1";
    const rawMeta = raw?._meta || null;
    const cfg = deepClone(raw);
    delete cfg._meta;
    resolveAutoFieldsLocally(cfg, opts);
    clampWin10(cfg);
    normalizeDesktopStorageEstimate(cfg, id);
    sanitizeFingerprintConfig(cfg);
    applyLauncherMediaDevicesPolicy(cfg, rawMeta, opts);
    return cfg;
  };

  // Target B1: Fresh Windows Tier-1 (win-amd-00001638 host-clamped 1536x864 @ 1.25x Win10 10.0.0)
  const prepareWinTier1 = () => {
    const cfg = deepClone(loadFp("win-amd-00001638"));
    clampWin10(cfg);
    clampScreenToHost(cfg, opts.hostWidth, opts.hostHeight, opts.hostDpr);
    normalizeDesktopStorageEstimate(cfg, "tier1-win-amd-00001638");
    alignSpeechDefaultVoice(cfg, opts.simulateLauncherFixes && profileOsOf(cfg) === HOST_OS);
    sanitizeFingerprintConfig(cfg);
    applyLauncherMediaDevicesPolicy(cfg, null, opts);
    return cfg;
  };

  // Target B2: Fresh Windows Tier-1 with real_gpu: true (strips webgl & webgpu, keeps WebGPU enabled)
  const prepareRealGpu = () => {
    const cfg = prepareWinTier1();
    delete cfg.webgl;
    delete cfg.webgpu;
    return cfg;
  };

  // Target B3: mac-m3-air15 (sanitized template, preserving native DPR 2 to test Accept-CH / RO parity)
  const prepareMacM3 = () => {
    const cfg = deepClone(loadFp("mac-m3-air15"));
    normalizeDesktopStorageEstimate(cfg, "mac-m3-air15");
    alignSpeechDefaultVoice(cfg, opts.simulateLauncherFixes && profileOsOf(cfg) === HOST_OS);
    sanitizeFingerprintConfig(cfg);
    applyLauncherMediaDevicesPolicy(cfg, null, opts);
    return cfg;
  };

  // Target B4: linux-uhd610 (sanitized template, no webgpu block, DPR 1, America/Chicago)
  const prepareLinuxUhd610 = () => {
    const cfg = deepClone(loadFp("linux-uhd610"));
    normalizeDesktopStorageEstimate(cfg, "linux-uhd610");
    alignSpeechDefaultVoice(cfg, opts.simulateLauncherFixes && profileOsOf(cfg) === HOST_OS);
    sanitizeFingerprintConfig(cfg);
    applyLauncherMediaDevicesPolicy(cfg, null, opts);
    return cfg;
  };

  return [
    {
      id: "stock_chrome",
      label: "Stock Chrome 159.0.8154.113 (Control)",
      bin: opts.stockChrome,
      isControl: true,
      widevinePrewarm: false,
      runMediaPerm: true,
      runWebrtcTcpOnly: true,
      buildConfig: null,
      extraArgs: [],
    },
    {
      id: "profile1",
      label: "ShardX + User Profile 1 (win-rx7800xt, Widevine prewarmed)",
      bin: opts.shardx,
      isControl: false,
      widevinePrewarm: true,
      runMediaPerm: true,
      runWebrtcTcpOnly: true,
      buildConfig: prepareProfile1,
      extraArgs: [],
    },
    {
      id: "win_amd_1638",
      label: "ShardX + win-amd-00001638 (Tier-1, 1536x864@1.25x Win10, Widevine)",
      bin: opts.shardx,
      isControl: false,
      widevinePrewarm: true,
      runMediaPerm: true,
      runWebrtcTcpOnly: true,
      buildConfig: prepareWinTier1,
      extraArgs: [],
    },
    {
      id: "win_amd_1638_no_widevine",
      label: "ShardX + win-amd-00001638 (standalone without Widevine prewarm)",
      bin: opts.shardx,
      isControl: false,
      widevinePrewarm: false,
      runMediaPerm: false,
      runWebrtcTcpOnly: false,
      buildConfig: prepareWinTier1,
      extraArgs: [],
    },
    {
      id: "real_gpu",
      label: "ShardX + win-amd-00001638 (real_gpu: true, Win10, Widevine)",
      bin: opts.shardx,
      isControl: false,
      widevinePrewarm: true,
      runMediaPerm: false,
      runWebrtcTcpOnly: false,
      buildConfig: prepareRealGpu,
      extraArgs: [],
    },
    {
      id: "mac_m3_air15",
      label: "ShardX + mac-m3-air15 (native template DPR 2, Europe/Madrid)",
      bin: opts.shardx,
      isControl: false,
      widevinePrewarm: true,
      runMediaPerm: true,
      runWebrtcTcpOnly: false,
      buildConfig: prepareMacM3,
      extraArgs: [],
    },
    {
      id: "linux_uhd610",
      label: "ShardX + linux-uhd610 (native template DPR 1, no WebGPU, America/Chicago)",
      bin: opts.shardx,
      isControl: false,
      widevinePrewarm: true,
      runMediaPerm: true,
      runWebrtcTcpOnly: false,
      buildConfig: prepareLinuxUhd610,
      extraArgs: [],
    },
  ];
}

async function launchBrowserProbe({
  id,
  bin,
  fpConfig,
  widevinePrewarm,
  widevineCache,
  extraArgs,
  routePath,
  srv,
  opts,
}) {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), `ab-parity-${id}-`));
  activeTempDirs.add(tmpRoot);
  const udd = path.join(tmpRoot, "udd");
  fs.mkdirSync(udd, { recursive: true });

  const token = crypto.randomBytes(12).toString("hex");
  const session = srv.registerSession(token);
  const url = `http://127.0.0.1:${srv.port}${routePath}?token=${token}`;

  let widevineStatus = { installed: false, reason: "not requested" };
  const args = [
    `--user-data-dir=${udd}`,
    "--no-first-run",
    "--no-default-browser-check",
  ];
  const env = { ...process.env };
  if (fpConfig) {
    const fpPath = path.join(udd, "fingerprint.json");
    fs.writeFileSync(fpPath, JSON.stringify(fpConfig), "utf8");
    args.push(`--fingerprint-profile=${fpPath}`);
    args.push("--hide-crash-restore-bubble");
    if (fpConfig.timezone && fpConfig.timezone !== "auto") {
      // Match launch.rs:1165 TZ env injection.
      env.TZ = fpConfig.timezone;
    }
    const useForceDpr = opts.forceDpr ?? opts.simulateLauncherFixes;
    const dpr = Number(fpConfig.screen?.device_pixel_ratio);
    if (useForceDpr && Number.isFinite(dpr) && dpr > 0) {
      args.push(`--force-device-scale-factor=${dpr}`);
    }
  }
  if (widevinePrewarm) {
    widevineStatus = installWidevineIntoUdd(widevineCache, udd);
  }
  args.push(...(extraArgs || []), url);

  let child = null;
  const startedAt = Date.now();
  try {
    child = spawn(bin, args, {
      env,
      stdio: "ignore",
      windowsHide: false,
      detached: process.platform !== "win32",
    });
    activeChildren.add(child);

    const exitEarly = new Promise((_, reject) => {
      child.once("error", reject);
      child.once("exit", (code, sig) => {
        reject(new Error(`Browser ${id} exited before reporting (code=${code}, sig=${sig})`));
      });
    });

    const timeout = new Promise((_, reject) => {
      const t = setTimeout(
        () => reject(new Error(`Timeout after ${opts.timeoutMs}ms waiting for ${id}`)),
        opts.timeoutMs,
      );
      t.unref?.();
    });

    const data = await Promise.race([session.promise, exitEarly, timeout]);
    return { data, elapsedMs: Date.now() - startedAt, widevineStatus };
  } finally {
    session.cleanup();
    if (child) {
      killProcessTree(child.pid);
      activeChildren.delete(child);
    }
    await new Promise((r) => setTimeout(r, 350));
    if (!opts.keepTemp) {
      if (await removeDirWithRetry(tmpRoot)) {
        activeTempDirs.delete(tmpRoot);
      }
    }
  }
}

async function runTarget(spec, srv, opts) {
  if (!fs.existsSync(spec.bin)) {
    throw new Error(`Binary not found for ${spec.id}: ${spec.bin}`);
  }
  const fpConfig = spec.buildConfig ? spec.buildConfig() : null;
  const mainRun = await launchBrowserProbe({
    id: spec.id,
    bin: spec.bin,
    fpConfig,
    widevinePrewarm: spec.widevinePrewarm,
    widevineCache: opts.widevineCache,
    extraArgs: spec.extraArgs,
    routePath: "/start",
    srv,
    opts,
  });

  // Separate isolated media-permission run so --use-fake-ui-for-media-stream never
  // perturbs the clean primary probe run.
  let mediaPerm = null;
  if (!opts.skipMediaPerm && spec.runMediaPerm) {
    const mpRun = await launchBrowserProbe({
      id: `${spec.id}-mperm`,
      bin: spec.bin,
      fpConfig,
      widevinePrewarm: false,
      widevineCache: opts.widevineCache,
      extraArgs: [...(spec.extraArgs || []), "--use-fake-ui-for-media-stream"],
      routePath: "/media-perm",
      srv,
      opts,
    });
    const { httpHeaders: _ignored, ...mpData } = mpRun.data;
    mediaPerm = mpData;
  }

  // Separate isolated WebRTC stun:<rand>x.invalid:3478 sub-run.
  // For ShardX targets, runs under exact tcp_only flags + local TCP-only SOCKS5 stub
  // (never dials external hosts). Omits --shardx-webrtc-public-ip in launcher-aligned mode
  // (passes it only under --legacy-launcher to reproduce the pre-fix fake-srflx bug).
  let webrtcTcpOnly = null;
  if (!opts.skipWebrtc && spec.runWebrtcTcpOnly) {
    let socksStub = null;
    try {
      const webrtcArgs = [...(spec.extraArgs || [])];
      if (!spec.isControl) {
        socksStub = await startLocalTcpOnlySocks5Stub();
        webrtcArgs.push(
          `--proxy-server=socks5://127.0.0.1:${socksStub.port}`,
          "--proxy-bypass-list=127.0.0.1;localhost",
          "--disable-quic",
          "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
          "--shardx-webrtc-policy=tcp_only",
        );
        if (!opts.simulateLauncherFixes) {
          webrtcArgs.push("--shardx-webrtc-public-ip=203.0.113.42");
        }
      }
      const wRun = await launchBrowserProbe({
        id: `${spec.id}-webrtc`,
        bin: spec.bin,
        fpConfig,
        widevinePrewarm: false,
        widevineCache: opts.widevineCache,
        extraArgs: webrtcArgs,
        routePath: "/webrtc-probe",
        srv,
        opts,
      });
      const { httpHeaders: _ignoredW, ...wData } = wRun.data;
      webrtcTcpOnly = wData;
    } finally {
      if (socksStub) await socksStub.close();
    }
  }

  return {
    id: spec.id,
    label: spec.label,
    elapsedMs: mainRun.elapsedMs,
    widevineRequested: Boolean(spec.widevinePrewarm),
    widevinePrewarm: mainRun.widevineStatus,
    configSummary: fpConfig
      ? {
          platform: fpConfig.navigator?.platform ?? null,
          platformVersion: fpConfig.client_hints?.platform_version ?? null,
          timezone: fpConfig.timezone ?? null,
          language: fpConfig.navigator?.language ?? null,
          dpr: fpConfig.screen?.device_pixel_ratio ?? null,
          screen: fpConfig.screen
            ? `${fpConfig.screen.width}x${fpConfig.screen.height} avail=${fpConfig.screen.avail_width}x${fpConfig.screen.avail_height}`
            : null,
          hasWebgl: Boolean(fpConfig.webgl),
          hasWebgpu: Boolean(fpConfig.webgpu),
          hasMediaDevices: Boolean(fpConfig.media_devices),
          speechLocalConfigured: Boolean(
            Array.isArray(fpConfig.speech?.voices) &&
              fpConfig.speech.voices.some((v) => v.local_service === true),
          ),
        }
      : null,
    mediaPerm,
    webrtcTcpOnly,
    data: mainRun.data,
  };
}

function summarizeDiffs(control, target) {
  const c = control.data;
  const t = target.data;
  const diffs = [];
  const cfg = target.configSummary || {};
  const isCrossOs = cfg.platform && cfg.platform !== "Windows";
  const isMac = cfg.platform === "macOS";
  const isLinux = cfg.platform === "Linux";

  const add = (probe, stockVal, targetVal, tag, note) => {
    diffs.push({ probe, stock: stockVal, target: targetVal, tag, note });
  };

  // --- 1. WebGPU ---
  const cGpu = c.webgpu;
  const tGpu = t.webgpu;
  if (cGpu.adapterPresent !== tGpu.adapterPresent) {
    add(
      "webgpu.adapterPresent",
      String(cGpu.adapterPresent),
      String(tGpu.adapterPresent),
      isLinux ? "EXPECTED_SPOOF" : "REPO_FIXABLE",
      isLinux
        ? "Linux desktop template intentionally nulls WebGPU adapter"
        : "Unexpected WebGPU adapter absence",
    );
  } else if (cGpu.adapterPresent && tGpu.adapterPresent) {
    const cInfo = `${cGpu.info?.vendor}/${cGpu.info?.architecture} [${cGpu.info?.subgroupMinSize}..${cGpu.info?.subgroupMaxSize}]`;
    const tInfo = `${tGpu.info?.vendor}/${tGpu.info?.architecture} [${tGpu.info?.subgroupMinSize}..${tGpu.info?.subgroupMaxSize}]`;
    const obs = tGpu.computeSubgroup?.observedMax;
    const min = tGpu.info?.subgroupMinSize;
    const max = tGpu.info?.subgroupMaxSize;
    const outOfRange = obs != null && min != null && max != null && (obs < min || obs > max);

    if (cInfo !== tInfo) {
      add(
        "webgpu.adapter.info",
        cInfo,
        `${tInfo} (wgsl=${obs})`,
        "EXPECTED_SPOOF",
        outOfRange
          ? "Claimed GPU adapter metadata (see webgpu.wgsl.subgroup_size contradiction below)"
          : `Claimed GPU metadata spoof (wgsl=${obs} is within declared [${min}..${max}])`,
      );
    }
    if (outOfRange) {
      add(
        "webgpu.wgsl.subgroup_size",
        `wgsl=${cGpu.computeSubgroup?.observedMax} in [${cGpu.info?.subgroupMinSize}..${cGpu.info?.subgroupMaxSize}]`,
        `wgsl=${obs} outside [${min}..${max}]`,
        isCrossOs ? "ENGINE_CPP_ONLY" : "REPO_FIXABLE",
        "Hardware WGSL @builtin(subgroup_size) contradicts declared adapter.info subgroup range",
      );
    }
    if (cGpu.featuresCount !== tGpu.featuresCount) {
      const cSet = new Set(cGpu.features);
      const tSet = new Set(tGpu.features);
      const extra = tGpu.features.filter((x) => !cSet.has(x));
      const missing = cGpu.features.filter((x) => !tSet.has(x));
      add(
        "webgpu.featuresCount",
        String(cGpu.featuresCount),
        `${tGpu.featuresCount} (+${extra.length}/-${missing.length})`,
        isCrossOs ? "EXPECTED_SPOOF" : "REPO_FIXABLE",
        `extra=[${extra.join(",")}] missing=[${missing.join(",")}]`,
      );
    }
    if (cGpu.limitsCount !== tGpu.limitsCount) {
      add(
        "webgpu.limitsCount",
        String(cGpu.limitsCount),
        String(tGpu.limitsCount),
        "ENGINE_CPP_ONLY",
        "Engine GPUSupportedLimits count differs from Stock Chrome",
      );
    }
  }

  // --- 2. WebGL ---
  const cGl2 = c.webgl.webgl2;
  const tGl2 = t.webgl.webgl2;
  if (cGl2.unmaskedVendor !== tGl2.unmaskedVendor || cGl2.unmaskedRenderer !== tGl2.unmaskedRenderer) {
    add(
      "webgl2.unmasked",
      `${cGl2.unmaskedVendor} | ${cGl2.unmaskedRenderer}`,
      `${tGl2.unmaskedVendor} | ${tGl2.unmaskedRenderer}`,
      "EXPECTED_SPOOF",
      "Profile-configured WebGL GPU string",
    );
  }
  if (isMac && tGl2.translatedBackend === "HLSL") {
    add(
      "webgl2.debug_shaders",
      cGl2.translatedBackend,
      `${tGl2.translatedBackend} (on claimed Metal macOS)`,
      "ENGINE_CPP_ONLY",
      "WEBGL_debug_shaders exposes Windows ANGLE HLSL backend on claimed macOS Metal profile",
    );
  } else if (isLinux && tGl2.translatedBackend === "HLSL") {
    add(
      "webgl2.debug_shaders",
      cGl2.translatedBackend,
      `${tGl2.translatedBackend} (on claimed OpenGL Linux)`,
      "ENGINE_CPP_ONLY",
      "WEBGL_debug_shaders exposes Windows ANGLE HLSL backend on claimed Linux OpenGL profile",
    );
  } else if (cGl2.translatedBackend !== tGl2.translatedBackend) {
    add(
      "webgl2.debug_shaders",
      cGl2.translatedBackend,
      tGl2.translatedBackend,
      "ENGINE_CPP_ONLY",
      "Translated shader backend differs",
    );
  }
  if (tGl2.nullExtensionCount > 0 || t.webgl.webgl1.nullExtensionCount > 0) {
    add(
      "webgl.nullExtensions",
      `gl1=${c.webgl.webgl1.nullExtensionCount}, gl2=${cGl2.nullExtensionCount}`,
      `gl1=${t.webgl.webgl1.nullExtensionCount} [${t.webgl.webgl1.nullExtensions.join(",")}], gl2=${tGl2.nullExtensionCount} [${tGl2.nullExtensions.join(",")}]`,
      "REPO_FIXABLE",
      "Advertised WebGL extensions return null from getExtension() (self-contradiction)",
    );
  }
  if (c.webgl.webgl1.extensionCount !== t.webgl.webgl1.extensionCount || cGl2.extensionCount !== tGl2.extensionCount) {
    add(
      "webgl.extensionCount",
      `gl1=${c.webgl.webgl1.extensionCount}, gl2=${cGl2.extensionCount}`,
      `gl1=${t.webgl.webgl1.extensionCount}, gl2=${tGl2.extensionCount}`,
      tGl2.nullExtensionCount > 0 || t.webgl.webgl1.nullExtensionCount > 0
        ? "REPO_FIXABLE"
        : isCrossOs
          ? "EXPECTED_SPOOF"
          : "REPO_FIXABLE",
      "WebGL supported extension list count differs from host Chrome",
    );
  }
  if (cGl2.maxTextureSize !== tGl2.maxTextureSize) {
    add(
      "webgl2.maxTextureSize",
      String(cGl2.maxTextureSize),
      String(tGl2.maxTextureSize),
      isCrossOs ? "EXPECTED_SPOOF" : "REPO_FIXABLE",
      "MAX_TEXTURE_SIZE differs",
    );
  }
  if (tGpu.adapterPresent && tGpu.info?.vendor && tGl2.available) {
    const inferredGlVendor = inferWebglVendor(tGl2.unmaskedVendor || "", tGl2.unmaskedRenderer || "");
    const gpuVendor = String(tGpu.info.vendor).trim().toLowerCase();
    if (inferredGlVendor && gpuVendor && inferredGlVendor !== gpuVendor) {
      add(
        "webgpu.webgl_vendor_parity",
        `webgl=${inferWebglVendor(cGl2.unmaskedVendor || "", cGl2.unmaskedRenderer || "")} == webgpu=${cGpu.info?.vendor}`,
        `webgl=${inferredGlVendor} vs webgpu=${gpuVendor}`,
        "REPO_FIXABLE",
        "WebGPU adapter.info.vendor disagrees with WebGL2 UNMASKED_VENDOR/RENDERER",
      );
    }
  }

  // --- 3. OS / UA-CH / HTTP Accept-CH / Emoji / Fonts ---
  const cHe = c.osFontsEmoji.uaData.highEntropy || {};
  const tHe = t.osFontsEmoji.uaData.highEntropy || {};
  if (cHe.uaFullVersion !== tHe.uaFullVersion) {
    add(
      "uaData.uaFullVersion",
      String(cHe.uaFullVersion),
      String(tHe.uaFullVersion),
      "ENGINE_CPP_ONLY",
      "ShardX chrome.dll is 159.0.8154.58 (V8 15.9.128.52); spoofing .113 against a .58 binary/V8 build would self-contradict — requires engine binary update",
    );
  }
  if (cHe.platformVersion !== tHe.platformVersion) {
    add(
      "uaData.platformVersion",
      `${c.osFontsEmoji.uaData.platform} ${cHe.platformVersion}`,
      `${t.osFontsEmoji.uaData.platform} ${tHe.platformVersion}`,
      isCrossOs ? "EXPECTED_SPOOF" : "REPO_FIXABLE",
      isCrossOs ? "Cross-OS platformVersion spoof" : "Windows platformVersion differs from host",
    );
  }

  // HTTP Accept-CH vs JS consistency
  const httpNav = t.httpHeaders?.nav || {};
  const httpFetch = t.httpHeaders?.fetch || {};
  const httpDpr = httpNav.dpr ?? httpFetch.dpr ?? httpNav["sec-ch-dpr"] ?? httpFetch["sec-ch-dpr"] ?? null;
  const jsDpr = t.display.window.devicePixelRatio;
  if (httpDpr !== null && Math.abs(Number(httpDpr) - jsDpr) > 0.01) {
    add(
      "http.Accept-CH.DPR_vs_JS",
      `http=${c.httpHeaders?.nav?.dpr ?? c.httpHeaders?.fetch?.dpr} js=${c.display.window.devicePixelRatio}`,
      `http=${httpDpr} vs js=${jsDpr}`,
      "REPO_FIXABLE",
      "HTTP DPR Client Hint leaks host scale when profile DPR != host DPR; fixed by passing --force-device-scale-factor=<dpr> in launch.rs & SDKs",
    );
  }
  const httpDm = httpNav["device-memory"] ?? httpFetch["device-memory"] ?? null;
  const jsDm = t.hwCanvasAudio.deviceMemory;
  if (httpDm !== null && jsDm !== null && Number(httpDm) !== Number(jsDm)) {
    add(
      "http.Accept-CH.Device-Memory_vs_JS",
      `http=${c.httpHeaders?.nav?.["device-memory"] ?? c.httpHeaders?.fetch?.["device-memory"]} js=${c.hwCanvasAudio.deviceMemory}`,
      `http=${httpDm} vs js=${jsDm}`,
      "ENGINE_CPP_ONLY",
      "HTTP Device-Memory header disagrees with JS navigator.deviceMemory",
    );
  }
  const httpPv = (httpNav["sec-ch-ua-platform-version"] ?? httpFetch["sec-ch-ua-platform-version"] ?? "").replace(/^"|"$/g, "");
  if (httpPv && tHe.platformVersion != null && httpPv !== tHe.platformVersion) {
    add(
      "http.Accept-CH.Platform-Version_vs_JS",
      `http="${(c.httpHeaders?.nav?.["sec-ch-ua-platform-version"] ?? "").replace(/^"|"$/g, "")}" js="${cHe.platformVersion}"`,
      `http="${httpPv}" vs js="${tHe.platformVersion}"`,
      "ENGINE_CPP_ONLY",
      "HTTP Sec-CH-UA-Platform-Version disagrees with JS userAgentData.platformVersion",
    );
  }

  // Emoji pixel hash
  if (
    c.osFontsEmoji.emoji.combinedHash !== t.osFontsEmoji.emoji.combinedHash ||
    c.osFontsEmoji.emoji.colorBitmask !== t.osFontsEmoji.emoji.colorBitmask
  ) {
    add(
      "emoji.segoe_ui_emoji",
      `hash=${c.osFontsEmoji.emoji.combinedHash} mask=${c.osFontsEmoji.emoji.colorBitmask}`,
      `hash=${t.osFontsEmoji.emoji.combinedHash} mask=${t.osFontsEmoji.emoji.colorBitmask}`,
      "ENGINE_CPP_ONLY",
      isCrossOs
        ? "Cross-OS profile hides Segoe UI Emoji but DirectWrite fallback still renders Win10 color bitmask=1"
        : "Segoe UI Emoji canvas pixel hash / color bitmask differs from Stock Chrome",
    );
  }

  // Fonts width & FontFace local(...) diffs
  const cFonts = new Map(c.osFontsEmoji.fonts.map((f) => [f.name, f]));
  const canvasFontDiffs = [];
  const localFontDiffs = [];
  for (const tf of t.osFontsEmoji.fonts) {
    const cf = cFonts.get(tf.name);
    if (!cf) continue;
    if (cf.canvasDetected !== tf.canvasDetected) {
      canvasFontDiffs.push(`${tf.name}(${cf.canvasDetected ? "yes" : "no"}->${tf.canvasDetected ? "yes" : "no"})`);
    }
    if (cf.fontFaceLocal !== tf.fontFaceLocal) {
      localFontDiffs.push(`${tf.name}(${cf.fontFaceLocal ? "yes" : "no"}->${tf.fontFaceLocal ? "yes" : "no"})`);
    }
  }
  if (canvasFontDiffs.length > 0) {
    add(
      "fonts.canvas25",
      `${c.osFontsEmoji.fonts.filter((f) => f.canvasDetected).length}/25 detected`,
      `${t.osFontsEmoji.fonts.filter((f) => f.canvasDetected).length}/25 (diffs: ${canvasFontDiffs.join(", ")})`,
      isCrossOs ? "EXPECTED_SPOOF" : "ENGINE_CPP_ONLY",
      isCrossOs
        ? "Cross-OS font allowlist intentionally hides Windows fonts"
        : "ShardX C++ default Win10 allowlist blocks installed Win10 fonts (static JSON fonts list is unsafe across heterogeneous hosts)",
    );
  }
  if (localFontDiffs.length > 0) {
    add(
      "fonts.fontFaceLocal25",
      `${c.osFontsEmoji.fonts.filter((f) => f.fontFaceLocal).length}/25 loaded`,
      `${t.osFontsEmoji.fonts.filter((f) => f.fontFaceLocal).length}/25 (diffs: ${localFontDiffs.join(", ")})`,
      isCrossOs ? "EXPECTED_SPOOF" : "ENGINE_CPP_ONLY",
      isCrossOs
        ? "Cross-OS FontFace local() filtering"
        : "ShardX C++ default Win10 local() allowlist blocks installed Win10 fonts (fix in fingerprint_config.cc)",
    );
  }

  // --- 4. Timezone / lastModified ---
  if (c.timezone.timeZone !== t.timezone.timeZone) {
    add(
      "timezone.resolved",
      `${c.timezone.timeZone} (off=${c.timezone.timezoneOffsetMin})`,
      `${t.timezone.timeZone} (off=${t.timezone.timezoneOffsetMin})`,
      "EXPECTED_SPOOF",
      "Profile-configured timezone",
    );
  }
  if (t.timezone.driftMin !== null && Math.abs(t.timezone.driftMin) > 2) {
    add(
      "timezone.lastModified_drift",
      `drift=${c.timezone.driftMin}m (lm=${c.timezone.lastModified})`,
      `drift=${t.timezone.driftMin}m (lm=${t.timezone.lastModified}, tzOff=${t.timezone.timezoneOffsetMin}, implied=${t.timezone.impliedOffsetMin})`,
      "ENGINE_CPP_ONLY",
      "createHTMLDocument('').lastModified leaks Windows host localtime (Win32 ignores POSIX TZ=IANA env var)",
    );
  }

  // --- 5. Display / monfp / ResizeObserver ---
  const cDisp = c.display;
  const tDisp = t.display;
  if (!tDisp.invariants.outerWidthLeAvail || !tDisp.invariants.outerHeightLeAvail) {
    add(
      "display.window_overflows_avail",
      `outer=${cDisp.window.outerWidth}x${cDisp.window.outerHeight} avail=${cDisp.screen.availWidth}x${cDisp.screen.availHeight}`,
      `outer=${tDisp.window.outerWidth}x${tDisp.window.outerHeight} avail=${tDisp.screen.availWidth}x${tDisp.screen.availHeight}`,
      "REPO_FIXABLE",
      "window.outerWidth/outerHeight exceeds screen.availWidth/availHeight",
    );
  }
  if (
    tDisp.resizeObserver.ratioDiffFromJsDpr !== null &&
    Math.abs(tDisp.resizeObserver.ratioDiffFromJsDpr) > 0.02
  ) {
    add(
      "display.ResizeObserver_DPR_mismatch",
      `roDpr=${cDisp.resizeObserver.observedDpr} jsDpr=${cDisp.window.devicePixelRatio}`,
      `roDpr=${tDisp.resizeObserver.observedDpr} vs jsDpr=${tDisp.window.devicePixelRatio}`,
      "REPO_FIXABLE",
      "ResizeObserver devicePixelContentBoxSize leaks host DPR; fixed by passing --force-device-scale-factor=<dpr> in launch.rs & SDKs",
    );
  }
  if (
    cDisp.screen.width !== tDisp.screen.width ||
    cDisp.screen.height !== tDisp.screen.height ||
    cDisp.screen.availTop !== tDisp.screen.availTop
  ) {
    add(
      "display.screen",
      `${cDisp.screen.width}x${cDisp.screen.height} avail=${cDisp.screen.availWidth}x${cDisp.screen.availHeight} top=${cDisp.screen.availTop} dpr=${cDisp.window.devicePixelRatio}`,
      `${tDisp.screen.width}x${tDisp.screen.height} avail=${tDisp.screen.availWidth}x${tDisp.screen.availHeight} top=${tDisp.screen.availTop} dpr=${tDisp.window.devicePixelRatio}`,
      "EXPECTED_SPOOF",
      "Profile-configured display geometry",
    );
  }

  // --- 6. Media / Speech / Storage / EME / AI / Automation ---
  const cMd = c.mediaEtc.mediaDevices;
  const tMd = t.mediaEtc.mediaDevices;
  if (
    cMd.count !== tMd.count ||
    cMd.shortestDeviceIdLen !== tMd.shortestDeviceIdLen ||
    cMd.hasDefault !== tMd.hasDefault ||
    cMd.hasCommunications !== tMd.hasCommunications
  ) {
    add(
      "mediaDevices.ungranted",
      `n=${cMd.count} (in=${cMd.counts?.audioinput},out=${cMd.counts?.audiooutput},vid=${cMd.counts?.videoinput}) minIdLen=${cMd.shortestDeviceIdLen} def=${cMd.hasDefault} comms=${cMd.hasCommunications}`,
      `n=${tMd.count} (in=${tMd.counts?.audioinput},out=${tMd.counts?.audiooutput},vid=${tMd.counts?.videoinput}) minIdLen=${tMd.shortestDeviceIdLen} def=${tMd.hasDefault} comms=${tMd.hasCommunications}`,
      isCrossOs ? "ENGINE_CPP_ONLY" : "REPO_FIXABLE",
      isCrossOs
        ? "Cross-OS synthetic media_devices count differs (omitting media_devices on Windows host would leak Windows devices)"
        : "Same-OS media_devices block with video_input_count=0 drops webcam; omitting media_devices on same-OS matches Stock Chrome",
    );
  }

  // Post-permission enumerateDevices comparison (when --use-fake-ui-for-media-stream sub-run ran)
  if (control.mediaPerm && target.mediaPerm) {
    const cm = control.mediaPerm;
    const tm = target.mediaPerm;
    if (Boolean(cm.gumError) !== Boolean(tm.gumError)) {
      add(
        "mediaDevices.getUserMedia",
        cm.gumError || "ok",
        tm.gumError || "ok",
        isCrossOs && cfg.hasMediaDevices ? "ENGINE_CPP_ONLY" : "REPO_FIXABLE",
        "Post-permission getUserMedia({ audio: true }) parity diverged from Stock Chrome",
      );
    }
    if (
      cm.count !== tm.count ||
      cm.shortestDeviceIdLen !== tm.shortestDeviceIdLen ||
      cm.hasDefault !== tm.hasDefault ||
      cm.hasCommunications !== tm.hasCommunications
    ) {
      add(
        "mediaDevices.granted",
        `n=${cm.count} minIdLen=${cm.shortestDeviceIdLen} def=${cm.hasDefault} comms=${cm.hasCommunications}`,
        `n=${tm.count} minIdLen=${tm.shortestDeviceIdLen} def=${tm.hasDefault} comms=${tm.hasCommunications}`,
        isCrossOs ? "ENGINE_CPP_ONLY" : "REPO_FIXABLE",
        isCrossOs
          ? "Cross-OS synthetic media_devices omits 'default' ID and hardcodes Intel SST labels (C++ engine fix needed for cross-OS)"
          : "Same-OS media_devices omits Windows 'default'/'communications' IDs and uses 64-char IDs + hardcoded Intel SST labels; omitting media_devices restores exact Stock Chrome parity",
      );
    }
    if (tm.syntheticPlaceholderCount > 0) {
      add(
        "mediaDevices.granted_synthetic_placeholder",
        "synthetic=0",
        `synthetic=${tm.syntheticPlaceholderCount}`,
        "REPO_FIXABLE",
        "Post-permission enumerateDevices() exposed synthetic/placeholder deviceId, groupId, or label",
      );
    }
  }

  if (tMd.syntheticPlaceholderCount > 0) {
    add(
      "mediaDevices.synthetic_placeholder",
      "synthetic=0",
      `synthetic=${tMd.syntheticPlaceholderCount}`,
      "REPO_FIXABLE",
      "enumerateDevices() exposed synthetic/placeholder deviceId, groupId, or label",
    );
  }

  const cSp = c.mediaEtc.speech;
  const tSp = t.mediaEtc.speech;
  if (tSp.duplicateVoiceCount > 0) {
    add(
      "speechSynthesis.duplicate_voices",
      `dups=${cSp.duplicateVoiceCount ?? 0}`,
      `dups=${tSp.duplicateVoiceCount}`,
      "REPO_FIXABLE",
      "speechSynthesis.getVoices() contains duplicate voice names",
    );
  }
  if (isCrossOs && tSp.hasMicrosoftVoice) {
    add(
      "speechSynthesis.os_voice_leak",
      "no foreign OS voices",
      `Microsoft voice leaked on claimed ${cfg.platform}`,
      "REPO_FIXABLE",
      "Windows SAPI voice leaked into cross-OS speechSynthesis.getVoices()",
    );
  }
  if (tSp.count === 0 || tSp.defaultCount !== 1 || tSp.defaultIndices?.[0] !== 0) {
    add(
      "speechSynthesis.default_invariant",
      `n=${cSp.count} defs=${JSON.stringify(cSp.defaultIndices)}`,
      `n=${tSp.count} defs=${JSON.stringify(tSp.defaultIndices)}`,
      "REPO_FIXABLE",
      "speechSynthesis.getVoices() must be non-empty with default=true exclusively at index 0",
    );
  }
  if (!isCrossOs && cfg.speechLocalConfigured && tSp.index0 && tSp.index0.localService !== true) {
    add(
      "speechSynthesis.local_first",
      `local=${cSp.index0?.localService}`,
      `[0]=${tSp.index0.name} (local=${tSp.index0.localService})`,
      "REPO_FIXABLE",
      "Same-OS desktop profile with local OS voices must keep localService=true at index 0",
    );
  }
  if (cfg.language && String(cfg.language).toLowerCase() !== "auto" && tSp.index0?.lang) {
    const wantPrimary = primaryLang(cfg.language);
    const gotPrimary = primaryLang(tSp.index0.lang);
    if (wantPrimary && gotPrimary !== wantPrimary && gotPrimary !== "en") {
      add(
        "speechSynthesis.index0_lang",
        `control=${cSp.index0?.lang}`,
        `[0]=${tSp.index0.name} (${tSp.index0.lang}) for profile lang=${cfg.language}`,
        "REPO_FIXABLE",
        "speechSynthesis.getVoices()[0].lang disagrees with profile navigator.language (and is not en-* fallback)",
      );
    }
  }
  if (
    cSp.count !== tSp.count ||
    cSp.index0?.name !== tSp.index0?.name ||
    cSp.index0?.localService !== tSp.index0?.localService
  ) {
    const strippedLocalOnCrossOs = isMac && cfg.speechLocalConfigured && tSp.localCount === 0;
    add(
      "speechSynthesis.getVoices",
      `n=${cSp.count} [0]=${cSp.index0?.name} (${cSp.index0?.lang}, local=${cSp.index0?.localService}, def=${cSp.index0?.default})`,
      `n=${tSp.count} [0]=${tSp.index0?.name} (${tSp.index0?.lang}, local=${tSp.index0?.localService}, def=${tSp.index0?.default})`,
      strippedLocalOnCrossOs ? "ENGINE_CPP_ONLY" : "EXPECTED_SPOOF",
      strippedLocalOnCrossOs
        ? "ShardX drops macOS local_service=true voices on Windows host (repo already promoted matching remote voice to index 0)"
        : "Profile-configured speech voice catalog",
    );
  }

  const cSt = c.mediaEtc.storage;
  const tSt = t.mediaEtc.storage;
  if (cSt.quota !== tSt.quota) {
    add(
      "storage.estimate.quota",
      `${cSt.quotaGiB} GiB (${cSt.quota})`,
      `${tSt.quotaGiB} GiB (${tSt.quota})`,
      "REPO_FIXABLE",
      "Storage estimate quota differs from Stock Chrome",
    );
  }

  const cWv = c.mediaEtc.widevine;
  const tWv = t.mediaEtc.widevine;
  if (cWv.supported !== tWv.supported) {
    add(
      "eme.widevine",
      `supported=${cWv.supported}`,
      `supported=${tWv.supported} (${tWv.error || "ok"})`,
      target.widevineRequested && !target.widevinePrewarm.installed ? "REPO_FIXABLE" : "ENGINE_CPP_ONLY",
      !target.widevineRequested
        ? "Standalone ShardX omits bundled WidevineCdm (binary packaging); mitigated when launcher pre-warms %APPDATA%\\shardx-launcher\\widevine-cdm into UDD"
        : target.widevinePrewarm.installed
          ? "Widevine rejected even with pre-warmed WidevineCdm in UDD"
          : `Launcher WidevineCdm prewarm failed: ${target.widevinePrewarm.reason}`,
    );
  }

  const cAi = c.mediaEtc.ai;
  const tAi = t.mediaEtc.ai;
  const cAiStr = `LD=${cAi.LanguageDetector.present}/${cAi.LanguageDetector.availability} LM=${cAi.LanguageModel.present}/${cAi.LanguageModel.availability}`;
  const tAiStr = `LD=${tAi.LanguageDetector.present}/${tAi.LanguageDetector.availability} LM=${tAi.LanguageModel.present}/${tAi.LanguageModel.availability}`;
  if (cAiStr !== tAiStr) {
    add(
      "builtin_ai.availability",
      cAiStr,
      tAiStr,
      "ENGINE_CPP_ONLY",
      "LanguageModel.availability() hangs/times out in ShardX (lacks Google optimization_guide_internal.dll) vs immediate 'unavailable' in Stock Chrome",
    );
  }

  if (c.mediaEtc.pasteAsHuman !== t.mediaEtc.pasteAsHuman) {
    add(
      "queryCommandSupported.PasteAsHuman",
      String(c.mediaEtc.pasteAsHuman),
      String(t.mediaEtc.pasteAsHuman),
      "ENGINE_CPP_ONLY",
      "Custom queryCommandSupported('PasteAsHuman') behavior differs",
    );
  }

  if (
    JSON.stringify(c.mediaEtc.chromeKeys) !== JSON.stringify(t.mediaEtc.chromeKeys) ||
    JSON.stringify(c.mediaEtc.chromeRuntimeKeys) !== JSON.stringify(t.mediaEtc.chromeRuntimeKeys)
  ) {
    add(
      "window.chrome.runtime",
      `chrome=${JSON.stringify(c.mediaEtc.chromeKeys)} runtime=${JSON.stringify(c.mediaEtc.chromeRuntimeKeys)}`,
      `chrome=${JSON.stringify(t.mediaEtc.chromeKeys)} runtime=${JSON.stringify(t.mediaEtc.chromeRuntimeKeys)}`,
      "ENGINE_CPP_ONLY",
      "window.chrome / chrome.runtime keys differ",
    );
  }

  if (c.mediaEtc.webdriver !== t.mediaEtc.webdriver) {
    add(
      "navigator.webdriver",
      String(c.mediaEtc.webdriver),
      String(t.mediaEtc.webdriver),
      "ENGINE_CPP_ONLY",
      "navigator.webdriver differs",
    );
  }

  // --- 7. hwfp / canvasfp / aint ---
  const cHw = c.hwCanvasAudio;
  const tHw = t.hwCanvasAudio;
  if (cHw.hardwareConcurrency !== tHw.hardwareConcurrency) {
    add(
      "hwfp.hardwareConcurrency",
      String(cHw.hardwareConcurrency),
      String(tHw.hardwareConcurrency),
      "EXPECTED_SPOOF",
      "Profile-configured hardwareConcurrency",
    );
  }
  if (cHw.deviceMemory !== tHw.deviceMemory) {
    add(
      "hwfp.deviceMemory",
      String(cHw.deviceMemory),
      String(tHw.deviceMemory),
      "EXPECTED_SPOOF",
      "Profile-configured deviceMemory",
    );
  }
  if (cHw.maxTouchPoints !== tHw.maxTouchPoints) {
    add(
      "hwfp.maxTouchPoints",
      String(cHw.maxTouchPoints),
      String(tHw.maxTouchPoints),
      "EXPECTED_SPOOF",
      "Profile-configured maxTouchPoints",
    );
  }
  if (cHw.fpu21Hash !== tHw.fpu21Hash) {
    add(
      "hwfp.fpu21Hash",
      cHw.fpu21Hash,
      tHw.fpu21Hash,
      "ENGINE_CPP_ONLY",
      "V8 libm Math.* IEEE-754 hash differs",
    );
  }
  if (cHw.canvasGeometryHash !== tHw.canvasGeometryHash) {
    add(
      "canvasfp.geometryHash",
      cHw.canvasGeometryHash,
      tHw.canvasGeometryHash,
      "ENGINE_CPP_ONLY",
      "2D canvas geometry/Arial rendering hash differs with noise disabled",
    );
  } else if (cHw.canvasHash !== tHw.canvasHash) {
    add(
      "canvasfp.monospaceLocaleHash",
      cHw.canvasHash,
      tHw.canvasHash,
      "EXPECTED_SPOOF",
      "Geometry/Arial canvas is bit-identical; generic 'monospace' differs due to spoofed locale/OS font mapping",
    );
  }
  if (cHw.audioHash !== tHw.audioHash) {
    add(
      "aint.audioHash",
      `${cHw.audioHash} (sum=${cHw.audioSum})`,
      `${tHw.audioHash} (sum=${tHw.audioSum})`,
      "ENGINE_CPP_ONLY",
      "OfflineAudioContext hash differs (noise disabled)",
    );
  }

  // --- 8. WebRTC stun:<rand>x.invalid:3478 tcp_only candidate & SDP consistency ---
  if (target.webrtcTcpOnly) {
    const cw = control.webrtcTcpOnly;
    const tw = target.webrtcTcpOnly;
    if (tw.error) {
      add(
        "webrtc.tcp_only.error",
        cw ? String(cw.error || "none") : "none",
        String(tw.error),
        "REPO_FIXABLE",
        "WebRTC invalid-STUN probe threw an unexpected error",
      );
    }
    if (tw.srflxCount > 0 || tw.sdpSrflxCount > 0) {
      add(
        "webrtc.tcp_only.invalid_stun_srflx",
        cw ? `srflx=${cw.srflxCount} (sdp=${cw.sdpSrflxCount})` : "srflx=0 (sdp=0)",
        `srflx=${tw.srflxCount} (sdp=${tw.sdpSrflxCount}) for ${tw.stunUrl}`,
        "REPO_FIXABLE",
        "Fabricated srflx candidate emitted for non-existent .invalid STUN host (remove --shardx-webrtc-public-ip in tcp_only)",
      );
    }
    if (tw.sdpMismatch) {
      add(
        "webrtc.tcp_only.sdp_consistency",
        cw ? `onice=${cw.oniceCandCount} == sdp=${cw.sdpCandCount}` : "onice == sdp",
        `onice=${tw.oniceCandCount} (srflx=${tw.srflxCount}) vs sdp=${tw.sdpCandCount} (srflx=${tw.sdpSrflxCount})`,
        "REPO_FIXABLE",
        "onicecandidate events contradict pc.localDescription.sdp candidate lines",
      );
    }
    if (tw.privateIpCount > 0) {
      add(
        "webrtc.tcp_only.private_ip_leak",
        "privateIps=0",
        `privateIps=${tw.privateIpCount}`,
        "REPO_FIXABLE",
        "Private/LAN IP leaked in WebRTC ICE candidates under tcp_only",
      );
    }
    if (cw && cw.finalState !== tw.finalState) {
      add(
        "webrtc.tcp_only.gathering_state",
        `${cw.finalState} (${cw.elapsedMs}ms, cands=${cw.oniceCandCount})`,
        `${tw.finalState} (${tw.elapsedMs}ms, cands=${tw.oniceCandCount})`,
        "ENGINE_CPP_ONLY",
        "Proxied tcp_only iceGatheringState remains in 'gathering' on .invalid STUN (known C++ engine behavior)",
      );
    }
  }

  return diffs;
}

function rawLocalHttpRequest({ port, method, reqPath, headers }) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port,
        method,
        path: reqPath,
        headers,
        timeout: 4000,
      },
      (res) => {
        let body = "";
        res.setEncoding("utf8");
        res.on("data", (chunk) => {
          body += chunk;
        });
        res.on("end", () => {
          resolve({
            status: res.statusCode ?? 0,
            headers: res.headers,
            body,
          });
        });
      },
    );
    req.on("timeout", () => req.destroy(new Error("request timeout")));
    req.on("error", reject);
    req.end();
  });
}

async function runApiBoundaryCheck(port) {
  const hostOk = `127.0.0.1:${port}`;
  const checks = [];
  const diffs = [];

  const isExactMinimalHealth = (res) => {
    if (res.status !== 200) return false;
    if (res.body.toLowerCase().includes("shardx-launcher")) return false;
    try {
      const parsed = JSON.parse(res.body);
      return (
        parsed &&
        typeof parsed === "object" &&
        !Array.isArray(parsed) &&
        Object.keys(parsed).length === 1 &&
        parsed.ok === true
      );
    } catch {
      return false;
    }
  };

  const hasCorsOrPna = (res) =>
    "access-control-allow-origin" in res.headers ||
    "access-control-allow-private-network" in res.headers;

  const cases = [
    {
      name: "api.health_unauth_minimal",
      method: "GET",
      reqPath: "/health",
      headers: { Host: hostOk },
      expected: '200 {"ok":true} (no shardx-launcher/name/version)',
      pass: (res) => isExactMinimalHealth(res),
      detail: "Unauthenticated GET /health must return exact {\"ok\":true} without branding/version",
    },
    {
      name: "api.host_reject_dns_rebind",
      method: "GET",
      reqPath: "/health",
      headers: { Host: `anti.bot:${port}` },
      expected: "403",
      pass: (res) => res.status === 403,
      detail: "Non-loopback Host header (DNS rebinding) must return 403",
    },
    {
      name: "api.host_reject_suffix_spoof",
      method: "GET",
      reqPath: "/health",
      headers: { Host: `127.0.0.1.evil.com:${port}` },
      expected: "403",
      pass: (res) => res.status === 403,
      detail: "Loopback-prefix spoofed Host header must return 403",
    },
    {
      name: "api.origin_reject_cross_site",
      method: "GET",
      reqPath: "/health",
      headers: { Host: hostOk, Origin: "https://anti.bot" },
      expected: "403 (no CORS/PNA headers)",
      pass: (res) => res.status === 403 && !hasCorsOrPna(res),
      detail: "Cross-site Origin header must return 403 without CORS/PNA headers",
    },
    {
      name: "api.origin_reject_null",
      method: "GET",
      reqPath: "/health",
      headers: { Host: hostOk, Origin: "null" },
      expected: "403 (no CORS/PNA headers)",
      pass: (res) => res.status === 403 && !hasCorsOrPna(res),
      detail: "Origin: null must return 403 without CORS/PNA headers",
    },
    {
      name: "api.origin_reject_options_preflight",
      method: "OPTIONS",
      reqPath: "/fingerprints",
      headers: { Host: hostOk, Origin: "https://anti.bot" },
      expected: "403 (no CORS/Allow headers)",
      pass: (res) => res.status === 403 && !hasCorsOrPna(res) && !("allow" in res.headers),
      detail: "Cross-origin OPTIONS preflight must return 403 before routing without Allow/CORS headers",
    },
    {
      name: "api.sec_fetch_site_reject_cross_site",
      method: "GET",
      reqPath: "/health",
      headers: { Host: hostOk, "Sec-Fetch-Site": "cross-site" },
      expected: "403",
      pass: (res) => res.status === 403,
      detail: "Sec-Fetch-Site: cross-site without Origin must return 403",
    },
    {
      name: "api.sec_fetch_site_reject_same_site",
      method: "GET",
      reqPath: "/health",
      headers: { Host: hostOk, "Sec-Fetch-Site": "same-site" },
      expected: "403",
      pass: (res) => res.status === 403,
      detail: "Sec-Fetch-Site: same-site without Origin must return 403",
    },
    {
      name: "api.origin_allow_same_loopback",
      method: "GET",
      reqPath: "/health",
      headers: { Host: hostOk, Origin: `http://${hostOk}`, "Sec-Fetch-Site": "same-origin" },
      expected: '200 {"ok":true}',
      pass: (res) => isExactMinimalHealth(res),
      detail: "Same-origin loopback request must still pass boundary guard",
    },
  ];

  for (const c of cases) {
    try {
      const res = await rawLocalHttpRequest({
        port,
        method: c.method,
        reqPath: c.reqPath,
        headers: c.headers,
      });
      const ok = c.pass(res);
      const actual = `${res.status} ${res.body.slice(0, 120)}`;
      checks.push({ name: c.name, ok, expected: c.expected, actual });
      if (!ok) {
        diffs.push({
          probe: c.name,
          stock: c.expected,
          target: actual,
          tag: "REPO_FIXABLE",
          note: c.detail,
        });
      }
    } catch (err) {
      const msg = String(err && err.message ? err.message : err);
      checks.push({ name: c.name, ok: false, expected: c.expected, actual: `error: ${msg}` });
      diffs.push({
        probe: c.name,
        stock: c.expected,
        target: `error: ${msg}`,
        tag: "REPO_FIXABLE",
        note: `Failed connecting to local API at 127.0.0.1:${port}: ${msg}`,
      });
      break;
    }
  }

  return {
    port,
    totalChecks: cases.length,
    passedChecks: checks.filter((x) => x.ok).length,
    checks,
    diffs,
  };
}

/**
 * Extract the body of `fn command_line(...)` from `src-tauri/src/launch.rs`
 * (everything between the opening `{` and matching closing `}`).
 */
function extractRustFnBody(src, fnSignaturePrefix) {
  const start = src.indexOf(fnSignaturePrefix);
  if (start === -1) return null;
  const braceOpen = src.indexOf("{", start);
  if (braceOpen === -1) return null;
  let depth = 0;
  let inLineComment = false;
  let inString = false;
  for (let i = braceOpen; i < src.length; i++) {
    const ch = src[i];
    const next = src[i + 1];
    if (inLineComment) {
      if (ch === "\n") inLineComment = false;
      continue;
    }
    if (!inString && ch === "/" && next === "/") {
      inLineComment = true;
      i++;
      continue;
    }
    if (ch === '"' && src[i - 1] !== "\\") {
      inString = !inString;
      continue;
    }
    if (inString) continue;
    if (ch === "{") depth++;
    else if (ch === "}") {
      depth--;
      if (depth === 0) return src.slice(braceOpen, i + 1);
    }
  }
  return null;
}

function stripRustLineComments(src) {
  return src
    .split(/\r?\n/)
    .map((line) => {
      let inStr = false;
      for (let i = 0; i < line.length; i++) {
        if (line[i] === '"' && line[i - 1] !== "\\") inStr = !inStr;
        if (!inStr && line[i] === "/" && line[i + 1] === "/") return line.slice(0, i);
      }
      return line;
    })
    .join("\n");
}

/**
 * Static stealth & corpus hygiene audit covering Zero-CDP flag gating in
 * `src-tauri/src/launch.rs`, cross-OS font leakage, and speech/mediaDevices/GPU
 * parity across the full 220-template `fingerprints/` corpus.
 */
export function runStaticHygieneChecks() {
  const checks = [];
  const diffs = [];
  const record = (name, ok, expected, actual, note) => {
    checks.push({ name, ok, expected, actual, note });
    if (!ok) {
      diffs.push({
        probe: name,
        stock: expected,
        target: actual,
        tag: "REPO_FIXABLE",
        note,
      });
    }
  };

  // 1. Zero-CDP flag hygiene in src-tauri/src/launch.rs
  if (!fs.existsSync(LAUNCH_RS_PATH)) {
    record(
      "static.zero_cdp_flag_hygiene",
      false,
      "launch.rs present and Zero-CDP clean",
      `missing ${LAUNCH_RS_PATH}`,
      "Cannot verify Zero-CDP flag gating because src-tauri/src/launch.rs is missing",
    );
  } else {
    const launchSrc = fs.readFileSync(LAUNCH_RS_PATH, "utf8");
    const cmdBodyRaw = extractRustFnBody(launchSrc, "fn command_line(");
    if (!cmdBodyRaw) {
      record(
        "static.zero_cdp_flag_hygiene",
        false,
        "command_line() parsed cleanly",
        "command_line() not found in launch.rs",
        "Unable to locate fn command_line() in src-tauri/src/launch.rs",
      );
    } else {
      const cmdCode = stripRustLineComments(cmdBodyRaw);
      const cdpBlock = extractRustFnBody(cmdCode, "if input.cdp");
      const outsideCdp = cdpBlock ? cmdCode.replace(cdpBlock, "") : cmdCode;

      const cdpFlagOutsideGate =
        /--remote-debugging-(?:port|pipe)/.test(outsideCdp) ||
        /--shardx-automation/.test(outsideCdp);
      const cdpFlagsInsideGate =
        Boolean(cdpBlock) &&
        cdpBlock.includes("--remote-debugging-port=0") &&
        cdpBlock.includes("--shardx-automation");

      const forbiddenFlags = [
        "--remote-allow-origins",
        "--enable-automation",
        "--disable-blink-features=AutomationControlled",
        "--shardx-webrtc-public-ip",
      ].filter((flag) => cmdCode.includes(flag));

      const busBlock = extractRustFnBody(cmdCode, "if opts.bus_port != 0");
      const busWiredOutsideCdp =
        Boolean(busBlock) &&
        outsideCdp.includes("--shardx-bus=127.0.0.1:") &&
        outsideCdp.includes("--shardx-bus-token=");

      const ok = !cdpFlagOutsideGate && cdpFlagsInsideGate && forbiddenFlags.length === 0 && busWiredOutsideCdp;
      const problems = [];
      if (cdpFlagOutsideGate) problems.push("CDP/automation flag emitted outside `if input.cdp`");
      if (!cdpFlagsInsideGate) problems.push("missing `if input.cdp` gate for CDP flags");
      if (forbiddenFlags.length > 0) problems.push(`forbidden flags in command_line: ${forbiddenFlags.join(", ")}`);
      if (!busWiredOutsideCdp) problems.push("Zero-CDP bus flags (--shardx-bus / --shardx-bus-token) missing outside `if input.cdp`");

      record(
        "static.zero_cdp_flag_hygiene",
        ok,
        "CDP/automation flags strictly gated on input.cdp; zero forbidden flags; bus flags wired for Zero-CDP",
        ok ? "PASS (Zero-CDP clean, bus wired)" : problems.join("; "),
        "Verifies launch.rs never emits --remote-debugging-port/--shardx-automation when enable_cdp==false and never emits forbidden anti-bot flags",
      );
    }
  }

  // 2. Full 220-template corpus audit: cross-OS font leakage, speech, mediaDevices, GPU parity
  const corpusReport = validateDirectory(FINGERPRINTS_DIR, { strictCorpus: true });
  const allIssues = [...corpusReport.errors, ...corpusReport.corpusErrors];

  const fontIssues = allIssues.filter((e) => e.rule === "cross-os-font-leak" || e.rule.startsWith("fonts-"));
  record(
    "static.corpus_cross_os_font_leakage",
    fontIssues.length === 0,
    "0 cross-OS font leaks across all templates",
    fontIssues.length === 0
      ? `PASS (${corpusReport.total}/${corpusReport.total} templates clean)`
      : `${fontIssues.length} issue(s): ${fontIssues.slice(0, 3).map((e) => `${e.file}: ${e.message}`).join(" | ")}`,
    "Ensures zero Windows/macOS/Linux/OEM font leaks across the fingerprint library",
  );

  const speechIssues = allIssues.filter((e) => e.rule.startsWith("speech-"));
  record(
    "static.corpus_speech_parity",
    speechIssues.length === 0,
    "0 speech voice parity errors across all templates",
    speechIssues.length === 0
      ? `PASS (${corpusReport.total}/${corpusReport.total} templates clean)`
      : `${speechIssues.length} issue(s): ${speechIssues.slice(0, 3).map((e) => `${e.file}: ${e.message}`).join(" | ")}`,
    "Ensures local-first, index-0 language match, OS-authentic voice catalog, and canonical remote Google voice ordering",
  );

  const mediaIssues = allIssues.filter((e) => e.rule.startsWith("media-devices-"));
  record(
    "static.corpus_media_devices_parity",
    mediaIssues.length === 0,
    "0 mediaDevices coherence errors across all templates",
    mediaIssues.length === 0
      ? `PASS (${corpusReport.total}/${corpusReport.total} templates clean)`
      : `${mediaIssues.length} issue(s): ${mediaIssues.slice(0, 3).map((e) => `${e.file}: ${e.message}`).join(" | ")}`,
    "Ensures realistic microphone/output/camera coherence and zero synthetic placeholder device IDs or labels",
  );

  const gpuIssues = allIssues.filter(
    (e) =>
      e.rule.startsWith("webgl-") ||
      e.rule.startsWith("webgpu-") ||
      e.rule.startsWith("win10-webgpu-") ||
      e.rule.startsWith("android-adreno-") ||
      e.rule.startsWith("android-mobile-"),
  );
  record(
    "static.corpus_gpu_parity",
    gpuIssues.length === 0,
    "0 WebGL/WebGPU parity errors across all templates",
    gpuIssues.length === 0
      ? `PASS (${corpusReport.total}/${corpusReport.total} templates clean)`
      : `${gpuIssues.length} issue(s): ${gpuIssues.slice(0, 3).map((e) => `${e.file}: ${e.message}`).join(" | ")}`,
    "Ensures WebGL<->WebGPU vendor/subgroup/backend parity, zero software rasterizers, Win10 WebGPU hygiene, and mobile compression rules",
  );

  const fullOk = corpusReport.ok && corpusReport.warningCount === 0 && corpusReport.total > 0;
  record(
    "static.corpus_strict_full",
    fullOk,
    `${corpusReport.total}/${corpusReport.total} valid, 0 errors, 0 warnings`,
    `${corpusReport.passed}/${corpusReport.total} valid, ${corpusReport.errorCount} error(s), ${corpusReport.warningCount} warning(s)`,
    "Full strict-corpus validation across all fingerprint templates",
  );

  return {
    totalChecks: checks.length,
    passedChecks: checks.filter((c) => c.ok).length,
    corpusSummary: {
      total: corpusReport.total,
      passed: corpusReport.passed,
      failed: corpusReport.failed,
      errorCount: corpusReport.errorCount,
      warningCount: corpusReport.warningCount,
      byPlatform: corpusReport.byPlatform,
    },
    checks,
    diffs,
  };
}

function formatMarkdownTable(control, results, apiCheck, staticChecks, opts) {
  const lines = [];
  lines.push("## AntiBot Local Parity Check — Control vs ShardX Targets");
  lines.push("");
  const effectiveForceDpr = opts.forceDpr ?? opts.simulateLauncherFixes;
  lines.push(
    `- **Mode:** \`simulateLauncherFixes=${opts.simulateLauncherFixes}\`, \`forceDpr=${effectiveForceDpr}\`, \`strict=${opts.strict}\`` +
      (opts.checkApiPort ? `, \`checkApiPort=${opts.checkApiPort}\`` : ""),
  );
  if (control) {
    lines.push(`- **Control:** ${control.label} (${control.elapsedMs} ms)`);
    lines.push(
      `- **Control baseline:** UA-CH \`${control.data.osFontsEmoji.uaData.highEntropy?.uaFullVersion}\` ` +
        `platform \`${control.data.osFontsEmoji.uaData.platform} ${control.data.osFontsEmoji.uaData.highEntropy?.platformVersion}\`, ` +
        `WebGPU \`${control.data.webgpu.info?.vendor}/${control.data.webgpu.info?.architecture} ` +
        `[${control.data.webgpu.info?.subgroupMinSize}..${control.data.webgpu.info?.subgroupMaxSize}] wgsl=${control.data.webgpu.computeSubgroup?.observedMax} ` +
        `feats=${control.data.webgpu.featuresCount} lims=${control.data.webgpu.limitsCount}\`, ` +
        `WebGL2 \`${control.data.webgl.webgl2.unmaskedRenderer}\` (${control.data.webgl.webgl2.translatedBackend}, ` +
        `gl1=${control.data.webgl.webgl1.extensionCount}, gl2=${control.data.webgl.webgl2.extensionCount}, maxTex=${control.data.webgl.webgl2.maxTextureSize}), ` +
        `Screen \`${control.data.display.screen.width}x${control.data.display.screen.height} avail=${control.data.display.screen.availWidth}x${control.data.display.screen.availHeight} ` +
        `outer=${control.data.display.window.outerWidth}x${control.data.display.window.outerHeight} dpr=${control.data.display.window.devicePixelRatio} roDpr=${control.data.display.resizeObserver.observedDpr}\`, ` +
        `TZ \`${control.data.timezone.timeZone} off=${control.data.timezone.timezoneOffsetMin} drift=${control.data.timezone.driftMin}m\`, ` +
        `Media(ungranted) \`n=${control.data.mediaEtc.mediaDevices.count} def=${control.data.mediaEtc.mediaDevices.hasDefault} comms=${control.data.mediaEtc.mediaDevices.hasCommunications}\`` +
        (control.mediaPerm
          ? `, Media(granted) \`n=${control.mediaPerm.count} minIdLen=${control.mediaPerm.shortestDeviceIdLen} def=${control.mediaPerm.hasDefault} comms=${control.mediaPerm.hasCommunications}\``
          : "") +
        (control.webrtcTcpOnly
          ? `, WebRTC(.invalid) \`state=${control.webrtcTcpOnly.finalState} cands=${control.webrtcTcpOnly.oniceCandCount} srflx=${control.webrtcTcpOnly.srflxCount} sdp=${control.webrtcTcpOnly.sdpCandCount}\``
          : "") +
        `, Speech \`n=${control.data.mediaEtc.speech.count} [0]=${control.data.mediaEtc.speech.index0?.name}\`, ` +
        `Storage \`${control.data.mediaEtc.storage.quotaGiB} GiB\`, ` +
        `Widevine \`${control.data.mediaEtc.widevine.supported}\`, ` +
        `AI \`LD=${control.data.mediaEtc.ai.LanguageDetector.availability}/LM=${control.data.mediaEtc.ai.LanguageModel.availability}\`, ` +
        `fpu21 \`${control.data.hwCanvasAudio.fpu21Hash}\`, canvasGeo \`${control.data.hwCanvasAudio.canvasGeometryHash}\`, audio \`${control.data.hwCanvasAudio.audioHash}\``,
    );
  }
  lines.push("");
  lines.push("| Target | Probe | Stock Chrome (Control) | ShardX Target | Tag | Detail |");
  lines.push("|---|---|---|---|---|---|");

  const esc = (s) => String(s ?? "").replace(/\|/g, "\\|").replace(/\r?\n/g, " ");
  let repoFixable = 0;
  let engineOnly = 0;
  let expectedSpoof = 0;

  if (control) {
    for (const r of results) {
      if (r.id === control.id) continue;
      const diffs = summarizeDiffs(control, r);
      if (diffs.length === 0) {
        lines.push(`| \`${r.id}\` | *(all probes)* | identical | identical | PASS | Zero divergences |`);
        continue;
      }
      for (const d of diffs) {
        if (d.tag === "REPO_FIXABLE") repoFixable++;
        else if (d.tag === "ENGINE_CPP_ONLY") engineOnly++;
        else expectedSpoof++;
        lines.push(
          `| \`${r.id}\` | \`${esc(d.probe)}\` | ${esc(d.stock)} | ${esc(d.target)} | \`${d.tag}\` | ${esc(d.note)} |`,
        );
      }
    }
  }

  if (apiCheck) {
    if (apiCheck.diffs.length === 0) {
      lines.push(
        `| \`local_api:${apiCheck.port}\` | \`api.boundary_and_health\` | ${apiCheck.totalChecks}/${apiCheck.totalChecks} checks | ${apiCheck.passedChecks}/${apiCheck.totalChecks} PASS | PASS | Host/Origin/Sec-Fetch-Site return 403 and unauth /health returns {"ok":true} |`,
      );
    } else {
      for (const d of apiCheck.diffs) {
        repoFixable++;
        lines.push(
          `| \`local_api:${apiCheck.port}\` | \`${esc(d.probe)}\` | ${esc(d.stock)} | ${esc(d.target)} | \`${d.tag}\` | ${esc(d.note)} |`,
        );
      }
    }
  }

  if (staticChecks) {
    if (staticChecks.diffs.length === 0) {
      lines.push(
        `| \`static_hygiene\` | \`zero_cdp+fonts+speech+media+gpu\` | ${staticChecks.totalChecks}/${staticChecks.totalChecks} checks | ${staticChecks.passedChecks}/${staticChecks.totalChecks} PASS | PASS | Zero-CDP launch.rs gating + ${staticChecks.corpusSummary.passed}/${staticChecks.corpusSummary.total} templates clean (0 errors, 0 warnings) |`,
      );
    } else {
      for (const d of staticChecks.diffs) {
        repoFixable++;
        lines.push(
          `| \`static_hygiene\` | \`${esc(d.probe)}\` | ${esc(d.stock)} | ${esc(d.target)} | \`${d.tag}\` | ${esc(d.note)} |`,
        );
      }
    }
  }

  lines.push("");
  lines.push(
    `**Summary:** \`REPO_FIXABLE=${repoFixable}\`, \`ENGINE_CPP_ONLY=${engineOnly}\`, \`EXPECTED_SPOOF=${expectedSpoof}\`` +
      (staticChecks ? `, \`STATIC_CHECKS=${staticChecks.passedChecks}/${staticChecks.totalChecks}\`` : "") +
      (opts.strict ? ` — **Strict gate:** \`${repoFixable === 0 ? "PASS" : "FAIL"}\`` : ""),
  );
  return { markdown: lines.join("\n"), counts: { repoFixable, engineOnly, expectedSpoof } };
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(
      "Usage: node scripts/antibot-parity-check.mjs [--strict] [--simulate-launcher-fixes|--legacy-launcher] [--check-api <port>] [--json [out.json]] [--targets id1,id2|none] [--skip-static] [--skip-media-perm] [--skip-webrtc] [--force-dpr|--no-force-dpr] [--timeout-ms 25000] [--keep-temp]",
    );
    return 0;
  }

  let staticChecks = null;
  if (!opts.skipStatic) {
    console.error("[parity] running static Zero-CDP, cross-OS font, speech, mediaDevices & GPU parity checks ...");
    staticChecks = runStaticHygieneChecks();
    console.error(
      `[parity] static hygiene checks: ${staticChecks.passedChecks}/${staticChecks.totalChecks} passed`,
    );
  }

  const skipBrowsers =
    opts.targets && opts.targets.length === 1 && opts.targets[0].toLowerCase() === "none";

  let specs = skipBrowsers ? [] : buildTargetSpecs(opts);
  if (!skipBrowsers && opts.targets && opts.targets.length > 0) {
    const wanted = new Set(opts.targets);
    wanted.add("stock_chrome");
    specs = specs.filter((s) => wanted.has(s.id));
  }

  const results = [];
  if (specs.length > 0) {
    const srv = await startLocalServer();
    try {
      for (const spec of specs) {
        console.error(`[parity] running ${spec.id}: ${spec.label} ...`);
        const res = await runTarget(spec, srv, opts);
        console.error(`[parity] completed ${spec.id} in ${res.elapsedMs}ms`);
        results.push(res);
      }
    } finally {
      await new Promise((r) => srv.server.close(() => r()));
      if (!opts.keepTemp && activeTempDirs.size > 0) {
        await new Promise((r) => setTimeout(r, 600));
        for (const dir of [...activeTempDirs]) {
          if (await removeDirWithRetry(dir, 12)) {
            activeTempDirs.delete(dir);
          }
        }
      }
    }
  }

  let apiCheck = null;
  if (opts.checkApiPort !== null) {
    console.error(`[parity] checking local API boundary on 127.0.0.1:${opts.checkApiPort} ...`);
    apiCheck = await runApiBoundaryCheck(opts.checkApiPort);
    console.error(
      `[parity] local API check: ${apiCheck.passedChecks}/${apiCheck.totalChecks} passed`,
    );
  }

  const control = results.find((r) => r.id === "stock_chrome") || null;
  const { markdown, counts } = formatMarkdownTable(control, results, apiCheck, staticChecks, opts);

  const diffsByTarget = control
    ? Object.fromEntries(
        results
          .filter((r) => r.id !== control.id)
          .map((r) => [r.id, summarizeDiffs(control, r)]),
      )
    : {};
  if (apiCheck) {
    diffsByTarget[`local_api:${apiCheck.port}`] = apiCheck.diffs;
  }
  if (staticChecks) {
    diffsByTarget.static_hygiene = staticChecks.diffs;
  }

  const payload = {
    generatedAt: new Date().toISOString(),
    summary: {
      ok: counts.repoFixable === 0,
      strictGate: opts.strict ? (counts.repoFixable === 0 ? "PASS" : "FAIL") : "UNENFORCED",
      counts: {
        ...counts,
        staticPassed: staticChecks ? staticChecks.passedChecks : 0,
        staticTotal: staticChecks ? staticChecks.totalChecks : 0,
      },
      targetsEvaluated: results.map((r) => r.id),
    },
    mode: {
      simulateLauncherFixes: opts.simulateLauncherFixes,
      forceDpr: opts.forceDpr ?? opts.simulateLauncherFixes,
      strict: opts.strict,
      skipStatic: opts.skipStatic,
      checkApiPort: opts.checkApiPort,
    },
    counts,
    control: control ? control.id : null,
    staticChecks,
    results,
    apiCheck,
    diffsByTarget,
  };

  if (opts.jsonPath) {
    fs.writeFileSync(opts.jsonPath, JSON.stringify(payload, null, 2), "utf8");
    console.error(`[parity] wrote JSON report to ${opts.jsonPath}`);
  }
  if (opts.jsonStdout) {
    console.log(JSON.stringify(payload, null, 2));
  } else {
    console.log(markdown);
  }
  if (opts.strict) {
    return counts.repoFixable === 0 ? 0 : 1;
  }
  return 0;
}

const isDirect =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));
if (isDirect) {
  main()
    .then((code) => process.exit(code))
    .catch((err) => {
      console.error("[parity] FATAL:", err);
      cleanupAllSync();
      process.exit(2);
    });
}
