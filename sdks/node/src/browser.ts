// Browser launch + lifecycle. Spawns the ShardX engine with the same
// spoofing flags the desktop launcher uses, plus pre-launch:
//
//   • resolveAutoFields    — fill timezone/language/geolocation from a
//     live geo lookup through the bound proxy.
//   • applyScreenStrategy — cap to host monitor (macOS) or replace with
//     the host monitor (Win/Linux), matching the launcher's
//     `clamp_screen_to_real_display` / `--shardx-real-screen` switch.
//   • probeUdpReach        — decide QUIC + WebRTC policy from a live probe
//     (SOCKS5 UDP_ASSOCIATE, HTTP bound UDP): QUIC on either family,
//     WebRTC relay on IPv4 (#179).
//   • probeTls             — TLS to an HTTP proxy on the same port, its
//     certificate checked by the ShardX roots; with `proxyTls` auto the
//     engine gets `https://` when it passed.
//   • ensureWidevine       — the Widevine CDM from Google, put into the
//     profile's user-data-dir before the engine starts.
import { spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { connect } from "node:net";
import { copyFileSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import { alignSpeechDefaultVoice, hasAutoFields, profileOsName, resolveAutoFields } from "./autoResolve.js";
import { type GeoInfo } from "./geo.js";
import { hostOsName } from "./host.js";
import { Profile, userDataDir, adoptLibraryFields, applyAppleWebGpuFeatures, applyChromeBrand, applyEngineVersion, applyRealGpu, configClaimsMobile } from "./profile.js";
import { checksProxyRoots } from "./engineCaps.js";
import { parseProxy, probeProxy, proxyTlsArgs, proxyToArg, proxyViaTls, udpReach, type ParsedProxy } from "./proxy.js";
import { normalizePlatform, settlePlatformVersion } from "./randomize.js";
import { defaultLauncherConfigDir, waitProfileReleased, type Runtime } from "./runtime.js";
import { sanitizeFingerprintConfig } from "./sanitize.js";
import { applyScreenStrategy, defaultScreenModeFor, realScreenWindowSize, type ScreenStrategy } from "./screen.js";
import { ensureWidevine, harvestWidevine, installWidevine, seedWidevineFromLauncher } from "./widevine.js";

export type WebRtcMode   = "auto" | "block" | "tcp_only";
/** Legacy alias retained for back-compat; prefer `ScreenStrategy`. */
export type ScreenMode   = ScreenStrategy;

const IANA_TZ_RE = /^(?:UTC|GMT|[A-Za-z][A-Za-z0-9_+-]*(?:\/[A-Za-z0-9_+-]+)+)$/;

/** Whether `tz` is a valid concrete IANA timezone safe for child process `TZ` env. */
export function validIanaTimezone(tz: unknown): tz is string {
  if (typeof tz !== "string") return false;
  const trimmed = tz.trim();
  if (!trimmed || trimmed.length > 64 || trimmed.toLowerCase() === "auto") return false;
  if (trimmed.includes("..")) return false;
  return IANA_TZ_RE.test(trimmed);
}

/**
 * Build the child browser process environment. When `config.timezone` is a valid
 * concrete IANA timezone, sets `TZ=<tz>` so POSIX `localtime()` / `document.lastModified`
 * agrees with ICU/V8 `getTimezoneOffset()`, unless the caller explicitly supplied `TZ`
 * in `userEnv`.
 */
export function buildBrowserEnv(
  config: Record<string, unknown>,
  baseEnv: NodeJS.ProcessEnv = process.env,
  userEnv?: Record<string, string>,
): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = { ...baseEnv };
  const callerSetTz = !!(userEnv && Object.prototype.hasOwnProperty.call(userEnv, "TZ"));
  if (!callerSetTz) {
    const rawTz = typeof config["timezone"] === "string" ? config["timezone"].trim() : "";
    if (validIanaTimezone(rawTz)) out["TZ"] = rawTz;
  }
  if (userEnv) Object.assign(out, userEnv);
  return out;
}

const noiseDefault = (): Record<string, Record<string, number | boolean>> => ({
  canvas:       { enabled: false, seed: 0 },
  webgl:        { enabled: false, seed: 0, intensity: 0 },
  audio:        { enabled: false, seed: 0 },
  client_rects: { enabled: false, seed: 0, max_offset: 0 },
  sensors:      { enabled: false, seed: 0 },
  fonts:        { enabled: false, seed: 0 },
});

/** Deterministic non-zero 32-bit FNV-1a of `<id>::<slot>`. */
function noiseSeed(id: string, slot: string): number {
  let h = 2166136261;
  const s = `${id}::${slot}`;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
  h >>>= 0;
  return h === 0 ? 1 : h;
}

/** Add the default noise block when absent, then fill any seed-0 vector with a
 *  stable per-profile value — without it every profile shares seed 0 and gets
 *  an identical canvas/audio/WebGL fingerprint. */
function applyNoiseSeeds(config: Record<string, unknown>, id: string): void {
  let noise = config["noise"] as Record<string, Record<string, unknown>> | undefined;
  if (!noise || typeof noise !== "object") {
    noise = noiseDefault();
    config["noise"] = noise;
  }
  for (const slot of Object.keys(noise)) {
    const block = noise[slot];
    if (block && typeof block === "object" && !block["seed"]) {
      block["seed"] = noiseSeed(id, slot);
    }
  }
}

/**
 * The profile config as the engine reads it, mirroring `engine_config()` in
 * `src-tauri/src/launch.rs`: strips `_meta`, omits `media_devices` on same-OS
 * desktop launches unless `_meta.media_devices_custom === true` (so Chromium
 * uses native OS enumeration), strips `ui_language` unless explicitly
 * `"profile"`, and runs `sanitizeFingerprintConfig()`. Returns a deep clone
 * without mutating `config`.
 */
export function engineConfig(
  config: Record<string, unknown>,
  hostOs: string = hostOsName(),
): Record<string, unknown> {
  const raw = JSON.parse(JSON.stringify(config)) as Record<string, unknown>;
  const meta = raw["_meta"];
  const mediaDevicesCustom = Boolean(
    meta && typeof meta === "object" && !Array.isArray(meta)
    && (meta as Record<string, unknown>)["media_devices_custom"] === true,
  );
  delete raw["_meta"];
  const profileOs = profileOsName(raw);
  const normHostOs = normalizePlatform(hostOs);
  const isMobile = configClaimsMobile(raw) || profileOs === "Android";
  if (!isMobile && profileOs && normHostOs && profileOs === normHostOs && !mediaDevicesCustom) {
    delete raw["media_devices"];
  }
  if (raw["ui_language"] !== "profile") {
    delete raw["ui_language"];
  }
  sanitizeFingerprintConfig(raw, hostOs);
  return raw;
}

/** Chromium/Dawn GPU shader cache subdirs relative to `<udd>`, matching `gpu_caps.rs`. */
export const SHADER_CACHE_SUBDIRS: readonly string[] = [
  "GPUPersistentCache",
  "Default/DawnWebGPUCache",
  "Default/DawnGraphiteCache",
  "Default/GPUCache",
];

export const SHADER_CACHE_META_FILE = "meta.json";

function isOsLitter(name: string): boolean {
  return name.startsWith("._") || name === ".DS_Store" || name === "Thumbs.db" || name === "desktop.ini";
}

function copyTree(src: string, dst: string): void {
  mkdirSync(dst, { recursive: true });
  for (const name of readdirSync(src)) {
    if (isOsLitter(name)) continue;
    const from = join(src, name);
    const to = join(dst, name);
    const st = lstatSync(from);
    if (st.isDirectory()) {
      copyTree(from, to);
    } else if (st.isSymbolicLink()) {
      const target = resolve(dirname(from), readlinkSync(from));
      if (statSync(target).isDirectory()) copyTree(target, to);
      else copyFileSync(target, to);
    } else if (st.isFile()) {
      copyFileSync(from, to);
    }
  }
}

/**
 * Seed missing GPU/Dawn shader cache subdirs from `cacheDir` into `<udd>` when
 * `meta.json` matches `(engineVersion, engineBuild)`. Never overwrites an
 * existing subdir in `<udd>`. Returns the number of subdirs seeded (fail-soft).
 */
export function prewarmGpuShaderCacheFrom(
  cacheDir: string,
  udd: string,
  engineVersion: string,
  engineBuild: string,
): number {
  try {
    if (!existsSync(cacheDir)) return 0;
    const metaPath = join(cacheDir, SHADER_CACHE_META_FILE);
    if (!existsSync(metaPath)) return 0;
    const meta = JSON.parse(readFileSync(metaPath, "utf8")) as Record<string, unknown>;
    if (meta["engine_version"] !== engineVersion || meta["engine_build"] !== engineBuild) {
      return 0;
    }
    let seeded = 0;
    for (const rel of SHADER_CACHE_SUBDIRS) {
      const segs = rel.split("/");
      const src = join(cacheDir, ...segs);
      try {
        if (!statSync(src).isDirectory()) continue;
      } catch {
        continue;
      }
      const dst = join(udd, ...segs);
      if (existsSync(dst)) continue;
      try {
        mkdirSync(dirname(dst), { recursive: true });
        copyTree(src, dst);
        seeded += 1;
      } catch {
        try { rmSync(dst, { recursive: true, force: true }); } catch { /* ignore */ }
      }
    }
    return seeded;
  } catch {
    return 0;
  }
}

/** Fail-soft pre-warm from the first matching GPU shader cache dir (SDK or launcher). */
export function prewarmGpuShaderCache(
  udd: string,
  engineVersion: string,
  engineBuild: string,
  cacheDirs: readonly string[],
): number {
  for (const dir of cacheDirs) {
    const n = prewarmGpuShaderCacheFrom(dir, udd, engineVersion, engineBuild);
    if (n > 0) return n;
  }
  return 0;
}

export interface LaunchOptions {
  proxy?: string;
  cdp?: boolean;
  /** Launch in Zero-CDP mode: omits `--remote-debugging-port` and `--shardx-automation`
   *  (even when `cdp: true` is passed) while keeping `--shardx-bus` if `busPort` is set. */
  zeroCdp?: boolean;
  /** true, or "light": headless in one process, about half the memory (a page crash closes the browser). */
  headless?: boolean | "light";
  /** A window without the browser's idle pages (spare tab process, Gemini, preloaded popups). */
  lean?: boolean;
  extraArgs?: string[];
  /** Claim the protected-video support a phone has. Mobile profiles only. */
  androidMedia?: boolean;
  /** No profile name in the address bar and the window title. */
  hideProfileName?: boolean;
  /** Virtual camera switch (`--shardx-camera`). Enabled by default matching the launcher; pass `false` to opt out. */
  camera?: boolean;
  /** Pass through the host's real GPU (strip spoofed webgl/webgpu and keep WebGPU enabled). */
  realGpu?: boolean;
  env?: Record<string, string>;
  webrtc?: WebRtcMode;
  /** @deprecated Ignored — `--shardx-webrtc-public-ip` is no longer emitted because it causes fabricated `srflx` candidates for `.invalid` STUN hosts. */
  webrtcPublicIp?: string;
  /** Override the UDP-probe auto-decision. */
  quic?: boolean;
  /** TLS to an HTTP proxy (same port, `https://` to the engine): undefined = when the TLS check
   *  passes, true = always (the engine refuses a bad certificate itself), false = never. An
   *  engine without the ShardX proxy roots (158.0.8127.36) gets no TLS either way: a warning
   *  for `true`. An https:// proxy is always TLS. */
  proxyTls?: boolean;
  /** Defaults to "cap_to_host" on macOS, "use_host" on Win/Linux. A phone always keeps its own screen. */
  screenMode?: ScreenStrategy;
  probeTimeoutMs?: number;
  /** Custom user-data-dir root. Defaults to ./shardx-profiles/<id>/. */
  userDataDir?: string;
  /** Loopback sync-bus port (`1..=65535`) emitted as `--shardx-bus=127.0.0.1:<port>`. */
  busPort?: number;
  /** Shared secret token emitted as `--shardx-bus-token=<token>` when `busPort` is set. */
  busToken?: string;
  /** Sync profile identifier emitted as `--shardx-sync-profile=<id>` when `busPort` is set (defaults to `profile.id`). */
  syncProfile?: string;
}

export interface BuildLaunchArgsInput {
  profile: Profile;
  fpFile: string;
  udd: string;
  opts: LaunchOptions;
  useRealScreen: boolean;
  useRealGpu: boolean;
  proxyArg?: string;
  proxyTlsFlags?: string[];
  quicEnabled?: boolean;
  webrtcMode: WebRtcMode;
  webrtcPublicIp?: string;
  x11?: boolean;
}

/** Merge a feature into the final `--disable-features=...` switch so operator
 *  `extraArgs` cannot clobber `--disable-features=WebGPUService` (Chromium only
 *  honors the last `--disable-features` flag). */
function mergeDisableFeature(argv: string[], feature: string): void {
  let idx = -1;
  for (let i = argv.length - 1; i >= 0; i--) {
    if (argv[i].startsWith("--disable-features=")) {
      idx = i;
      break;
    }
  }
  if (idx < 0) {
    argv.push(`--disable-features=${feature}`);
    return;
  }
  const existing = argv[idx]
    .slice("--disable-features=".length)
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  if (!existing.includes(feature)) existing.push(feature);
  argv[idx] = `--disable-features=${existing.join(",")}`;
}

/** Format `screen.device_pixel_ratio` cleanly (e.g. `1`, `1.25`, `2`, `2.8125`) when finite and > 0. */
function formatDeviceScaleFactor(config: Record<string, unknown>): string | null {
  const scr = config["screen"];
  if (!scr || typeof scr !== "object" || Array.isArray(scr)) return null;
  const raw = (scr as Record<string, unknown>)["device_pixel_ratio"];
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw <= 0) return null;
  const s = raw.toFixed(6).replace(/0+$/, "").replace(/\.$/, "");
  if (!s || s === "0" || s === "-0") return String(raw);
  return s;
}

/** Pure launch-flag builder mirroring `command_line` in `src-tauri/src/launch.rs`. */
export function buildLaunchArgs(input: BuildLaunchArgsInput): string[] {
  const { profile, fpFile, udd, opts, useRealScreen, useRealGpu } = input;
  const extra = opts.extraArgs ?? [];
  const argv: string[] = [
    `--fingerprint-profile=${fpFile}`,
    `--user-data-dir=${udd}`,
    "--no-first-run",
  ];
  const disableWebGpu = !useRealGpu && !profile.hasWebGPU && !profile.claimsLinuxDesktop;
  if (opts.camera !== false) {
    argv.push("--shardx-camera");
  }
  if (opts.androidMedia && profile.claimsMobile) {
    argv.push("--shardx-android-media");
  }
  const enableCdp = Boolean(opts.cdp) && !opts.zeroCdp;
  if (opts.hideProfileName) argv.push("--shardx-hide-profile-name");
  if (!opts.headless && !enableCdp) {
    argv.push("--hide-crash-restore-bubble");
  }
  // Engine-side real-screen switch only fires when host screen size was resolved
  // under use_host, and is paired with explicit landscape --window-size so
  // Chromium does not fall back to a portrait default window.
  if (useRealScreen) {
    argv.push("--shardx-real-screen");
    if (!extra.some((a) => a.startsWith("--window-size"))) {
      const winSize = realScreenWindowSize(profile.config);
      if (winSize) argv.push(`--window-size=${winSize[0]},${winSize[1]}`);
    }
  }
  // Keep JS devicePixelRatio, ResizeObserver devicePixelContentBoxSize, and
  // HTTP Accept-CH: DPR / Sec-CH-DPR consistent with the profile's DPR.
  if (!extra.some((a) => a === "--force-device-scale-factor" || a.startsWith("--force-device-scale-factor="))) {
    const dpr = formatDeviceScaleFactor(profile.config);
    if (dpr) argv.push(`--force-device-scale-factor=${dpr}`);
  }
  if (input.proxyArg) {
    argv.push(`--proxy-server=${input.proxyArg}`);
    if (input.proxyTlsFlags?.length) argv.push(...input.proxyTlsFlags);
    argv.push(input.quicEnabled ? "--enable-quic" : "--disable-quic");
  }
  if (input.webrtcMode === "block") {
    argv.push(
      "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
      "--shardx-webrtc-policy=block",
    );
  } else if (input.webrtcMode === "tcp_only") {
    argv.push(
      "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
      "--shardx-webrtc-policy=tcp_only",
    );
  }
  if (enableCdp) {
    // Gates the Motion domain, which every synthesised click and keystroke
    // goes through. Without it `Motion.createPointer` comes back as "wasn't
    // found": the domain is absent from Schema.getDomains and
    // /json/protocol rather than merely disabled, which is what keeps it
    // free when nobody uses it. `--remote-allow-origins=*` is intentionally
    // omitted so web pages cannot connect cross-origin to the ephemeral CDP port
    // while local CDP clients (no Origin header) still connect cleanly.
    argv.push("--remote-debugging-port=0", "--shardx-automation");
  }
  if (typeof opts.busPort === "number" && Number.isInteger(opts.busPort) && opts.busPort >= 1 && opts.busPort <= 65535) {
    argv.push(`--shardx-bus=127.0.0.1:${opts.busPort}`);
    argv.push(`--shardx-bus-token=${opts.busToken ?? ""}`);
    argv.push(`--shardx-sync-profile=${opts.syncProfile && opts.syncProfile.length > 0 ? opts.syncProfile : profile.id}`);
  }
  if (opts.headless) {
    argv.push("--headless=new");
    if (opts.headless === "light") argv.push("--shardx-light");
  } else if (opts.lean) {
    argv.push("--shardx-lean");
  }
  // Pin X11 (XWayland under Wayland) when DISPLAY is set on Linux, matching launch.rs.
  if (input.x11 && !extra.some((a) => a.startsWith("--ozone-platform"))) {
    argv.push("--ozone-platform=x11");
  }
  if (extra.length) argv.push(...extra);
  // A Linux profile keeps navigator.gpu and answers the adapter request with
  // nothing, as Chrome on Linux does; realGpu keeps real host WebGPU enabled.
  // Chromium 159 honors `--disable-features=WebGPUService` (makes requestAdapter()
  // return null while preserving WebGL). Merged after `extraArgs` so an
  // operator `--disable-features=...` flag never overrides `WebGPUService`.
  if (disableWebGpu) {
    mergeDisableFeature(argv, "WebGPUService");
  }
  return argv;
}

/**
 * Ask the browser to quit with CDP `Browser.close`, the way the launcher closes a
 * profile: it writes out what pages saved and exits, where a signal on Windows
 * ends it on the spot (#130). One masked text frame over a plain socket: Node
 * has no WebSocket before 22. Resolves true when the request went out.
 */
export function closeOverCdp(wsUrl: string, timeoutMs = 2000): Promise<boolean> {
  return new Promise((resolve) => {
    const u = new URL(wsUrl);
    const sock = connect(Number(u.port), u.hostname);
    const done = (ok: boolean) => {
      clearTimeout(timer);
      sock.destroy();
      resolve(ok);
    };
    const timer = setTimeout(() => done(false), timeoutMs);
    sock.once("error", () => done(false));
    sock.once("connect", () => {
      const key = randomBytes(16).toString("base64");
      sock.write(`GET ${u.pathname} HTTP/1.1\r\nHost: ${u.host}\r\nUpgrade: websocket\r\n` +
        `Connection: Upgrade\r\nSec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`);
    });
    sock.once("data", (buf) => {
      if (!buf.toString("latin1").startsWith("HTTP/1.1 101")) return done(false);
      const payload = Buffer.from('{"id":1,"method":"Browser.close"}');
      const mask = randomBytes(4);
      const frame = Buffer.alloc(6 + payload.length);
      frame[0] = 0x81;
      frame[1] = 0x80 | payload.length;
      mask.copy(frame, 2);
      for (let i = 0; i < payload.length; i++) frame[6 + i] = payload[i] ^ mask[i % 4];
      sock.write(frame, () => done(true));
    });
  });
}

export class BrowserSession {
  private _stopped = false;

  constructor(
    readonly pid: number,
    readonly userDataDir: string,
    readonly cdpUrl: string | null,
    readonly process: ChildProcess,
    readonly proxyUdpMs: number | null = null,
    readonly quicEnabled: boolean = false,
    readonly webrtcMode: WebRtcMode = "auto",
    readonly geo: GeoInfo | null = null,
    /** TLS to the proxy: the engine got `https://`. */
    readonly proxyTls: boolean = false,
    /** Whether this session was launched in Zero-CDP mode. */
    readonly zeroCdp: boolean = false,
  ) {}

  /** Closes the browser and resolves once it has let go of the profile. */
  async stop(timeoutMs = 5000): Promise<void> {
    if (this._stopped) return;
    this._stopped = true;
    try {
      await this.end(timeoutMs);
    } finally {
      // Chromium started elevated on Windows restarts itself without admin rights, so the
      // browser holding the profile is not always our process (as the launcher's watch_lock).
      await waitProfileReleased(this.userDataDir, timeoutMs);
    }
  }

  private async end(timeoutMs: number): Promise<void> {
    const running = !!this.process.pid && this.process.exitCode === null && this.process.signalCode === null;
    const gone = running ? new Promise<void>((resolve) => this.process.once("exit", () => resolve())) : Promise.resolve();
    const exitsWithin = (ms: number) => new Promise<boolean>((resolve) => {
      const t = setTimeout(() => resolve(false), ms);
      void gone.then(() => { clearTimeout(t); resolve(true); });
    });
    // A session with CDP is closed the way the launcher closes it, also once our process is gone
    // (the browser it handed over to); the signals below are what is left when that is not possible.
    if (this.cdpUrl && await closeOverCdp(this.cdpUrl) && await exitsWithin(timeoutMs)) return;
    if (!running) return;
    try { this.process.kill("SIGTERM"); } catch { /* already gone */ }
    if (await exitsWithin(timeoutMs)) return;
    try { this.process.kill("SIGKILL"); } catch { /* ignore */ }
    await exitsWithin(2000);
  }
}

export class Browser {
  constructor(private readonly runtime: Runtime) {}

  async launch(profile: Profile, opts: LaunchOptions = {}): Promise<BrowserSession> {
    // Auto-install on first use (high-level ShardX.launch already does
    // this; the call is here too so low-level Browser.launch users
    // don't have to remember).
    await this.runtime.install();

    const parsed: ParsedProxy | null = opts.proxy ? parseProxy(opts.proxy) : null;

    // ---- pre-launch: UDP probe + TLS choice, auto-resolve, screen strategy ------
    // SOCKS5 relays UDP by UDP_ASSOCIATE, an HTTP proxy by bound UDP, in TLS or not.
    let reach = udpReach(null, null);
    let useTls = false;
    let route: ParsedProxy | null = parsed;
    if (parsed) {
      const stickyPath = this.runtime.proxyTlsStickyPath;
      // An engine without the ShardX proxy roots refuses https:// to our proxy: plain for it.
      const engineTls = checksProxyRoots(this.runtime.binaryPath);
      const probed = await probeProxy(parsed, opts.proxyTls, opts.probeTimeoutMs ?? 6000, { stickyPath, engineTls });
      reach = probed.udp;
      useTls = probed.tls;
      const tlsError = probed.check?.error;
      if (tlsError && (useTls || opts.proxyTls)) console.warn(`[shardx] TLS to proxy ${parsed.host}: ${tlsError}`);
      if (reach.error && reach.error !== tlsError) console.warn(`[shardx] UDP probe failed for proxy ${parsed.host}: ${reach.error}`);
      // With TLS the SDK's own requests (geo, Widevine) go to the proxy over TLS too.
      if (useTls) route = proxyViaTls(parsed, stickyPath);
    }

    let geo: GeoInfo | null = null;
    if (hasAutoFields(profile.config)) {
      geo = await resolveAutoFields(profile.config, route);
    }

    // A phone keeps its own screen whatever the option says, as in the launcher (#131).
    const mode: ScreenStrategy = profile.claimsMobile ? "profile" : opts.screenMode ?? defaultScreenModeFor(profile.platform);
    const appliedHost = applyScreenStrategy(profile.config, mode);
    const useRealScreen = mode === "use_host" && appliedHost;
    const proxyUdpMs = reach.ms;
    const quicEnabled = opts.quic ?? (parsed !== null && reach.quic);
    let webrtcMode: WebRtcMode = opts.webrtc ?? "auto";
    if (webrtcMode === "auto" && parsed !== null && !reach.webrtc) webrtcMode = "tcp_only";

    // ---- profile + udd ----------------------------------------------
    const udd = userDataDir(this.runtime, profile.id, opts.userDataDir);
    console.log(`[shardx] profile '${profile.id}' → ${udd}`);
    // Keep the spoofed Chrome version coherent with the installed engine,
    // regardless of where the profile config came from (library / file / dict).
    applyEngineVersion(profile.config, this.runtime.chromiumVersion, this.runtime.greaseBrand,
                       this.runtime.greaseVersion, this.runtime.tls,
                       this.runtime.claimedChromiumVersion(profile.platform, profile.claimsMobile));
    adoptLibraryFields(profile.config, this.runtime.fingerprintsDir);
    applyAppleWebGpuFeatures(profile.config);
    settlePlatformVersion(profile.config);
    if (profile.claimsMobile) applyChromeBrand(profile.config);
    const useRealGpu = Boolean(opts.realGpu) || profile.usesRealGpu;
    if (useRealGpu) applyRealGpu(profile.config);
    alignSpeechDefaultVoice(profile.config);
    applyNoiseSeeds(profile.config, profile.id);
    sanitizeFingerprintConfig(profile.config);
    const fpFile = join(udd, "fingerprint.json");
    writeFileSync(fpFile, JSON.stringify(engineConfig(profile.config)));

    // Widevine from Google before the first start, through this profile's proxy:
    // Chrome ships with its CDM and this engine does not. Fail-soft seed from
    // the launcher's shared cache first if present.
    const cdm = this.runtime.widevineCacheDir;
    const launcherCdm = join(defaultLauncherConfigDir(), "widevine-cdm");
    seedWidevineFromLauncher(cdm, launcherCdm);
    await ensureWidevine(cdm, this.runtime.chromiumVersion, route);
    // Keep a newer CDM the engine fetched for itself, then hand the cached one to this profile.
    try { harvestWidevine(cdm, udd); } catch (e) { console.warn(`[shardx] Widevine harvest skipped: ${(e as Error).message}`); }
    let widevineInstalled: string | undefined;
    try { widevineInstalled = installWidevine(cdm, udd); } catch (e) { console.warn(`[shardx] Widevine not put in place: ${(e as Error).message}`); }
    if (!widevineInstalled) {
      try { installWidevine(launcherCdm, udd); } catch { /* fail-soft */ }
    }
    // Fail-soft GPU/Dawn shader cache pre-warm if harvested by SDK or launcher.
    prewarmGpuShaderCache(udd, this.runtime.chromiumVersion, this.runtime.engineBuild, [
      this.runtime.gpuShaderCacheDir,
      join(defaultLauncherConfigDir(), "gpu-shader-cache"),
    ]);

    const spawnEnv = buildBrowserEnv(profile.config, process.env, opts.env);
    const x11 = process.platform === "linux" && Boolean(spawnEnv["DISPLAY"]);
    const enableCdp = Boolean(opts.cdp) && !opts.zeroCdp;
    const cdpMarker = join(udd, "DevToolsActivePort");
    if (enableCdp && existsSync(cdpMarker)) rmSync(cdpMarker, { force: true });

    const argv = buildLaunchArgs({
      profile,
      fpFile,
      udd,
      opts,
      useRealScreen,
      useRealGpu,
      proxyArg: parsed ? proxyToArg(route ?? parsed) : undefined,
      proxyTlsFlags: parsed && useTls ? proxyTlsArgs(this.runtime.proxyTlsStickyPath) : undefined,
      quicEnabled,
      webrtcMode,
      x11,
    });

    const child = spawn(this.runtime.binaryPath, argv, {
      env: spawnEnv,
      stdio: "ignore",
      detached: process.platform !== "win32",
    });

    const cdpUrl = enableCdp ? await readCdpEndpoint(udd, 15_000) : null;
    return new BrowserSession(
      child.pid!, udd, cdpUrl, child, proxyUdpMs, quicEnabled, webrtcMode, geo, useTls, Boolean(opts.zeroCdp),
    );
  }
}

async function readCdpEndpoint(udd: string, timeoutMs: number): Promise<string | null> {
  const marker = join(udd, "DevToolsActivePort");
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(marker)) {
      try {
        const firstLine = readFileSync(marker, "utf8").split("\n")[0].trim();
        const port = parseInt(firstLine, 10);
        if (!Number.isNaN(port)) {
          const r = await fetch(`http://127.0.0.1:${port}/json/version`);
          if (r.ok) {
            const data = await r.json() as { webSocketDebuggerUrl?: string };
            if (data.webSocketDebuggerUrl) return data.webSocketDebuggerUrl;
          }
        }
      } catch { /* keep polling */ }
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  return null;
}
