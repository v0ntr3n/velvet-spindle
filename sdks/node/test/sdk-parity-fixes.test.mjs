// Cross-SDK parity & security regression tests:
// - Platform alias normalization ("Win32", "MacIntel", "Linux x86_64", "Linux armv81")
// - Unconditional Win10 WebGPU feature stripping in settlePlatformVersion
// - alignSpeechDefaultVoice index-0 reorder + exact > primary > en-US + Android voices
// - engineConfig() stripping _meta & non-"profile" ui_language
// - launch({ randomize: true }) calling randomizeDeviceClaims
// - geoCheckVia HTTPS fallback chain (ip-api.com -> ipapi.co -> ipwho.is)
// - hostLocaleFrom stripping @modifier
// - SOCKS5 BND.ADDR RFC1918/loopback/link-local replacement & ATYP=0x03 domain handling
// - Fail-soft Widevine launcher auto-staging & GPU shader cache pre-warm
import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:net";
import { createSocket } from "node:dgram";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  Profile,
  Runtime,
  ShardX,
  alignSpeechDefaultVoice,
  buildLaunchArgs,
  claimsWindows10,
  defaultScreenModeFor,
  engineConfig,
  geoCheckVia,
  hostLocaleFrom,
  hostScreenScale,
  hostScreenSize,
  isReachableRelayIp,
  normalizePlatform,
  prewarmGpuShaderCache,
  prewarmGpuShaderCacheFrom,
  probeUdpReach,
  providerChain,
  randomizeDeviceClaims,
  randomizeHardware,
  randomizePlatformVersionForHost,
  resolveSocks5BindHost,
  seedWidevineFromLauncher,
  settlePlatformVersionForHost,
  WINDOWS11_WEBGPU_FEATURES,
} from "../dist/index.js";

test("normalizePlatform normalizes JS navigator.platform aliases across randomize/screen/runtime", () => {
  assert.equal(normalizePlatform("Win32"), "Windows");
  assert.equal(normalizePlatform("Win64"), "Windows");
  assert.equal(normalizePlatform("MacIntel"), "macOS");
  assert.equal(normalizePlatform("darwin"), "macOS");
  assert.equal(normalizePlatform("Linux x86_64"), "Linux");
  assert.equal(normalizePlatform("X11"), "Linux");
  assert.equal(normalizePlatform("Linux armv81"), "Android");
  assert.equal(normalizePlatform("Plan 9"), "");

  assert.equal(defaultScreenModeFor("MacIntel"), "cap_to_host");
  assert.equal(defaultScreenModeFor("Win32"), "use_host");
  assert.equal(defaultScreenModeFor("Linux x86_64"), "use_host");
  assert.equal(defaultScreenModeFor("Linux armv81"), "profile");

  // Win32 profile settles platform_version AND drops Win11 WebGPU features even on non-Win10 host.
  const win32 = {
    navigator: { platform: "Win32", platform_version: "10.0.0" },
    client_hints: { platform_version: "10.0.0" },
    webgpu: { features: ["subgroups", ...WINDOWS11_WEBGPU_FEATURES] },
  };
  assert.equal(claimsWindows10(win32), true);
  assert.equal(settlePlatformVersionForHost(win32, 26100), true);
  assert.deepEqual(win32.webgpu.features, ["subgroups"]);
  assert.equal(settlePlatformVersionForHost(win32, 26100), false, "idempotent once stripped");

  // Unconditional drop on null host build too (e.g. macOS/Linux host running Win10 profile).
  const win10OnMacHost = {
    navigator: { platform: "Windows", platform_version: "5.0.0" },
    client_hints: { platform_version: "5.0.0" },
    webgpu: { features: ["depth-clip-control", "subgroup-size-control", "atomic-vec2u-min-max"] },
  };
  assert.equal(settlePlatformVersionForHost(win10OnMacHost, null), true);
  assert.equal(win10OnMacHost.navigator.platform_version, "10.0.0");
  assert.deepEqual(win10OnMacHost.webgpu.features, ["depth-clip-control"]);

  // MacIntel chip-gated settling & randomizeDeviceClaims & randomizeHardware.
  const macIntel = {
    _meta: { gpu_preset_id: "mac-m4-mbp14" },
    navigator: { platform: "MacIntel", platform_version: "14.7" },
    client_hints: { platform_version: "14.7" },
    webgl: { renderer: "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)" },
    connection: { rtt_msec: 0 },
  };
  assert.equal(settlePlatformVersionForHost(macIntel, null), true);
  assert.equal(macIntel.navigator.platform_version, "15.8.2");
  randomizeHardware(macIntel);
  assert.equal(macIntel.navigator.hardware_concurrency, 10);
  randomizeDeviceClaims(macIntel);
  assert.ok([44100, 48000].includes(macIntel.audio.sample_rate));

  // Linux x86_64 randomizePlatformVersion & randomizeDeviceClaims.
  const linuxAlias = {
    navigator: { platform: "Linux x86_64" },
    client_hints: {},
    connection: { rtt_msec: 0 },
  };
  randomizePlatformVersionForHost(linuxAlias, null);
  assert.ok(typeof linuxAlias.navigator.platform_version === "string" && linuxAlias.navigator.platform_version.includes("."));
  randomizeDeviceClaims(linuxAlias);
  assert.equal(linuxAlias.webauthn.uvpa, false);

  // Runtime.claimedChromiumVersion resolves aliases against canonical desktop_chromium_versions keys.
  const rt = new Runtime({ cacheDir: mkdtempSync(join(tmpdir(), "shardx-rt-norm-")) });
  rt._desktopVersions = { Windows: "159.0.8154.59", macOS: "159.0.8154.59", Linux: "159.0.8154.58" };
  assert.equal(rt.claimedChromiumVersion("Win32", false), "159.0.8154.59");
  assert.equal(rt.claimedChromiumVersion("MacIntel", false), "159.0.8154.59");
  assert.equal(rt.claimedChromiumVersion("Linux x86_64", false), "159.0.8154.58");
});

test("alignSpeechDefaultVoice reorders index 0 with exact > primary > en-US precedence and populates Android voices", () => {
  const mkVoices = () => [
    { name: "Microsoft Irina - Russian (Russia)", lang: "ru-RU", local_service: true, is_default: true },
    { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
    { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
    { name: "Google UK English Female", lang: "en-GB", local_service: false, is_default: false },
    { name: "Google français", lang: "fr-FR", local_service: false, is_default: false },
  ];

  // Exact BCP-47 match moves to index 0 (en-GB beats en-US even if en-US was already default).
  const enGb = { navigator: { language: "en-GB" }, speech: { voices: mkVoices() } };
  assert.equal(alignSpeechDefaultVoice(enGb), true);
  assert.equal(enGb.speech.voices[0].lang, "en-GB");
  assert.equal(enGb.speech.voices[0].is_default, true);
  assert.ok(enGb.speech.voices.slice(1).every((v) => v.is_default === false));
  assert.equal(alignSpeechDefaultVoice(enGb), false, "idempotent once aligned");

  // Primary prefix match (en-AU -> en-US at index 0).
  const enAu = { navigator: { language: "en-AU" }, speech: { voices: mkVoices() } };
  assert.equal(alignSpeechDefaultVoice(enAu), true);
  assert.equal(enAu.speech.voices[0].lang, "en-US");

  // Unsupported locale (vi-VN / pl-PL) falls back to en-US (never keeps ru-RU / de-DE at index 0).
  const vi = { navigator: { language: "vi-VN" }, speech: { voices: mkVoices() } };
  assert.equal(alignSpeechDefaultVoice(vi), true);
  assert.equal(vi.speech.voices[0].lang, "en-US");
  assert.equal(vi.speech.voices[0].is_default, true);

  // Empty defaults (all is_default=false) still aligns index 0.
  const noDef = {
    navigator: { language: "fr-FR" },
    speech: { voices: mkVoices().map((v) => ({ ...v, is_default: false })) },
  };
  assert.equal(alignSpeechDefaultVoice(noDef), true);
  assert.equal(noDef.speech.voices[0].lang, "fr-FR");
  assert.equal(noDef.speech.voices[0].is_default, true);

  // Android profile with absent speech gets locale-matched voices at index 0 (never as_IN).
  const android = {
    navigator: { language: "vi-VN", user_agent: "Mozilla/5.0 (Linux; Android 14; Pixel 8)" },
    client_hints: { mobile: true, platform: "Android" },
  };
  assert.equal(alignSpeechDefaultVoice(android), true);
  assert.ok(Array.isArray(android.speech.voices) && android.speech.voices.length >= 2);
  assert.equal(android.speech.voices[0].lang, "vi-VN");
  assert.equal(android.speech.voices[0].is_default, true);
  assert.equal(android.speech.voices[0].local_service, true);
});

test("engineConfig strips _meta and non-profile ui_language without mutating source config", () => {
  const src = {
    name: "p1",
    _meta: { gpu_preset_id: "win-rtx4060", real_gpu: true },
    ui_language: "host",
    navigator: { platform: "Windows" },
  };
  const out = engineConfig(src);
  assert.equal("_meta" in out, false);
  assert.equal("ui_language" in out, false);
  assert.equal(src._meta.gpu_preset_id, "win-rtx4060", "original config stays intact");

  const optIn = engineConfig({ name: "p2", _meta: { x: 1 }, ui_language: "profile" });
  assert.equal("_meta" in optIn, false);
  assert.equal(optIn.ui_language, "profile");
});

test("ShardX.launch({ randomize: true }) wires randomizeDeviceClaims", async () => {
  const root = mkdtempSync(join(tmpdir(), "shardx-launch-rand-"));
  const sdk = new ShardX({ cacheDir: join(root, "cache"), profilesDir: join(root, "profiles") });
  sdk.runtime.install = async () => {};
  let captured = null;
  sdk.browser.launch = async (profile) => {
    captured = profile.config;
    return { pid: 1 };
  };

  const p = new Profile({
    navigator: { platform: "Linux x86_64", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    audio: { sample_rate: 12345 },
    webauthn: { uvpa: true },
    connection: { rtt_msec: 999 },
  }, "lin-1");
  await sdk.launch(p, { randomize: true });
  assert.ok(captured !== null);
  assert.ok([44100, 48000].includes(captured.audio.sample_rate));
  assert.equal(captured.webauthn.uvpa, false);
  assert.ok([50, 100, 150].includes(captured.connection.rtt_msec));
});

test("geoCheckVia falls back to HTTPS ipapi.co and ipwho.is on error / empty IP", async () => {
  assert.deepEqual(providerChain("ip-api.com"), ["ip-api.com", "ipapi.co", "ipwho.is"]);
  assert.deepEqual(providerChain("ipapi.co"), ["ipapi.co", "ip-api.com", "ipwho.is"]);

  const seenUrls = [];
  const geo = await geoCheckVia(null, "ip-api.com", async (url) => {
    seenUrls.push(url);
    if (url.includes("ip-api.com")) return { status: "fail", message: "quota" };
    if (url.includes("ipapi.co")) return { error: true, reason: "RateLimited" };
    return {
      success: true,
      ip: "198.51.100.7",
      country: "Germany",
      country_code: "DE",
      region: "Berlin",
      city: "Berlin",
      connection: { isp: "ExampleNet" },
      timezone: { id: "Europe/Berlin" },
      latitude: 52.52,
      longitude: 13.4,
    };
  });
  assert.equal(seenUrls.length, 3);
  assert.equal(geo.provider, "ipwho.is");
  assert.equal(geo.ip, "198.51.100.7");
  assert.equal(geo.timezone, "Europe/Berlin");
  assert.equal(geo.countryCode, "DE");

  // Empty IP triggers fallback instead of succeeding silently.
  const geo2 = await geoCheckVia(null, "ip-api.com", async (url) => {
    if (url.includes("ip-api.com")) return { status: "success", query: "" };
    return { ip: "203.0.113.9", country_name: "Japan", country_code: "JP", timezone: "Asia/Tokyo", latitude: 35.68, longitude: 139.76 };
  });
  assert.equal(geo2.provider, "ipapi.co");
  assert.equal(geo2.ip, "203.0.113.9");
});

test("hostLocaleFrom strips @modifier and .charset", () => {
  assert.equal(hostLocaleFrom({ LANG: "sr_RS@latin" }), "sr-RS");
  assert.equal(hostLocaleFrom({ LC_ALL: "de_DE.UTF-8@euro" }), "de-DE");
  assert.equal(hostLocaleFrom({ LC_MESSAGES: "ca_ES@valencia" }), "ca-ES");
  assert.equal(hostLocaleFrom({ LANG: "C.UTF-8" }), null);
});

test("SOCKS5 BND.ADDR replaces RFC1918/loopback/link-local and handles ATYP=0x03 domains", async () => {
  for (const bad of ["0.0.0.0", "127.0.0.1", "10.0.0.1", "172.16.0.1", "172.31.255.254", "192.168.1.5", "169.254.1.1", "::", "::1", "fc00::1", "fe80::1", "::ffff:10.0.0.1"]) {
    assert.equal(isReachableRelayIp(bad), false, bad);
  }
  for (const ok of ["203.0.113.5", "172.15.0.1", "172.32.0.1", "2001:4860:4864:5:8000::1"]) {
    assert.equal(isReachableRelayIp(ok), true, ok);
  }

  // RFC1918 IPv4 -> falls back to peer IP.
  assert.equal(await resolveSocks5BindHost(0x01, Buffer.from([10, 0, 0, 5]), "203.0.113.9"), "203.0.113.9");
  // Public IPv4 -> preserved.
  assert.equal(await resolveSocks5BindHost(0x01, Buffer.from([198, 51, 100, 4]), "203.0.113.9"), "198.51.100.4");
  // ATYP=0x03 domain resolving to public IP -> used; resolving to RFC1918 -> falls back to peer.
  assert.equal(
    await resolveSocks5BindHost(0x03, Buffer.from("relay.example"), "203.0.113.9", async () => ["10.0.0.2", "198.51.100.8"]),
    "198.51.100.8",
  );
  assert.equal(
    await resolveSocks5BindHost(0x03, Buffer.from("internal.local"), "203.0.113.9", async () => ["192.168.0.5"]),
    "203.0.113.9",
  );

  // Live loopback SOCKS5 server returning RFC1918 10.0.0.99 (ATYP=0x01) AND ATYP=0x03 "internal.invalid"
  // both fall back to peer 127.0.0.1 and successfully relay STUN.
  const MAGIC = Buffer.from([0x21, 0x12, 0xa4, 0x42]);
  for (const replyBody of [
    Buffer.from([0x05, 0x00, 0x00, 0x01, 10, 0, 0, 99]),
    Buffer.concat([Buffer.from([0x05, 0x00, 0x00, 0x03, 16]), Buffer.from("internal.invalid")]),
  ]) {
    const relay = createSocket("udp4");
    await new Promise((r) => relay.bind(0, "127.0.0.1", r));
    relay.on("message", (d, from) => {
      const txn = d.subarray(18, 30);
      const ans = Buffer.concat([d.subarray(0, 10), Buffer.from([0x01, 0x01, 0x00, 0x00]), MAGIC, txn]);
      relay.send(ans, from.port, from.address);
    });
    const server = createServer((c) => {
      let step = 0;
      c.on("data", () => {
        if (step++ === 0) return c.write(Buffer.from([0x05, 0x00]));
        const portBuf = Buffer.alloc(2);
        portBuf.writeUInt16BE(relay.address().port, 0);
        c.write(Buffer.concat([replyBody, portBuf]));
      });
    });
    await new Promise((r) => server.listen(0, "127.0.0.1", r));
    try {
      const reach = await probeUdpReach({ scheme: "socks5", host: "127.0.0.1", port: server.address().port }, 3000, false);
      assert.equal(reach.webrtc, true);
      assert.equal(reach.quic, true);
    } finally {
      server.close();
      relay.close();
    }
  }
});

test("fail-soft Widevine launcher auto-staging and GPU shader cache pre-warm", () => {
  const root = mkdtempSync(join(tmpdir(), "shardx-cache-seed-"));
  const sdkWidevine = join(root, "sdk", "widevine-cdm");
  const launcherWidevine = join(root, "launcher", "widevine-cdm");

  // Absent launcher cache is fail-soft no-op.
  assert.equal(seedWidevineFromLauncher(sdkWidevine, launcherWidevine), undefined);

  // Present launcher cache seeds SDK cache.
  mkdirSync(launcherWidevine, { recursive: true });
  writeFileSync(join(launcherWidevine, "manifest.json"), JSON.stringify({ version: "4.10.2891.0" }));
  writeFileSync(join(launcherWidevine, "cdm.bin"), "payload");
  assert.equal(seedWidevineFromLauncher(sdkWidevine, launcherWidevine), "4.10.2891.0");
  assert.equal(readFileSync(join(sdkWidevine, "cdm.bin"), "utf8"), "payload");
  // Same or older version is skipped.
  assert.equal(seedWidevineFromLauncher(sdkWidevine, launcherWidevine), undefined);

  // GPU shader cache pre-warm: matches version+build, skips mismatched, never overwrites existing.
  const shaderCache = join(root, "launcher", "gpu-shader-cache");
  mkdirSync(join(shaderCache, "Default", "DawnWebGPUCache"), { recursive: true });
  mkdirSync(join(shaderCache, "GPUPersistentCache"), { recursive: true });
  writeFileSync(join(shaderCache, "meta.json"), JSON.stringify({ engine_version: "159.0.8154.58", engine_build: "b1" }));
  writeFileSync(join(shaderCache, "Default", "DawnWebGPUCache", "blob.bin"), "shader-1");
  writeFileSync(join(shaderCache, "GPUPersistentCache", "blob.bin"), "shader-2");

  const udd = join(root, "udd");
  mkdirSync(join(udd, "GPUPersistentCache"), { recursive: true });
  writeFileSync(join(udd, "GPUPersistentCache", "existing.bin"), "keep-me");

  // Mismatched build seeds nothing.
  assert.equal(prewarmGpuShaderCacheFrom(shaderCache, udd, "159.0.8154.58", "b2"), 0);
  // Matching build seeds only missing subdirs and preserves existing GPUPersistentCache.
  assert.equal(prewarmGpuShaderCache(udd, "159.0.8154.58", "b1", [join(root, "missing"), shaderCache]), 1);
  assert.equal(readFileSync(join(udd, "Default", "DawnWebGPUCache", "blob.bin"), "utf8"), "shader-1");
  assert.equal(readFileSync(join(udd, "GPUPersistentCache", "existing.bin"), "utf8"), "keep-me");
  assert.equal(existsSync(join(udd, "GPUPersistentCache", "blob.bin")), false);
});

test("buildLaunchArgs never emits --shardx-webrtc-public-ip in tcp_only proxy launches", () => {
  const win = new Profile({ navigator: { platform: "Windows" } }, "webrtc-1");
  const args = buildLaunchArgs({
    profile: win,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: { webrtc: "tcp_only", webrtcPublicIp: "203.0.113.42" },
    useRealScreen: false,
    useRealGpu: false,
    proxyArg: "socks5://127.0.0.1:1080",
    quicEnabled: false,
    webrtcMode: "tcp_only",
    webrtcPublicIp: "203.0.113.42",
  });
  assert.ok(args.includes("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
  assert.ok(args.includes("--shardx-webrtc-policy=tcp_only"));
  assert.ok(args.includes("--disable-quic"));
  assert.equal(args.some((a) => a.startsWith("--shardx-webrtc-public-ip")), false);
});

test("buildLaunchArgs emits --force-device-scale-factor for integer/fractional DPR and honors extraArgs override", () => {
  const cases = [
    [1, "--force-device-scale-factor=1"],
    [2, "--force-device-scale-factor=2"],
    [1.25, "--force-device-scale-factor=1.25"],
    [2.8125, "--force-device-scale-factor=2.8125"],
  ];
  for (const [dpr, expected] of cases) {
    const p = new Profile({
      navigator: { platform: "Windows" },
      screen: { width: 1920, height: 1080, device_pixel_ratio: dpr },
    }, `dpr-${dpr}`);
    const args = buildLaunchArgs({
      profile: p,
      fpFile: "/tmp/fp.json",
      udd: "/tmp/udd",
      opts: {},
      useRealScreen: false,
      useRealGpu: false,
      webrtcMode: "auto",
    });
    assert.ok(args.includes(expected), `expected ${expected} in ${args.join(" ")}`);
  }

  // Non-positive, non-finite, or missing DPR omits the flag.
  for (const bad of [0, -1.25, Number.NaN, Number.POSITIVE_INFINITY, undefined]) {
    const p = new Profile({
      navigator: { platform: "Windows" },
      screen: bad === undefined ? { width: 1920, height: 1080 } : { width: 1920, height: 1080, device_pixel_ratio: bad },
    }, "dpr-bad");
    const args = buildLaunchArgs({
      profile: p,
      fpFile: "/tmp/fp.json",
      udd: "/tmp/udd",
      opts: {},
      useRealScreen: false,
      useRealGpu: false,
      webrtcMode: "auto",
    });
    assert.equal(args.some((a) => a.startsWith("--force-device-scale-factor")), false);
  }

  // Explicit extraArgs override prevents duplicate emission (both `=value` and separate-arg forms).
  const p = new Profile({
    navigator: { platform: "macOS" },
    screen: { width: 1710, height: 1112, device_pixel_ratio: 2 },
  }, "dpr-override");
  for (const extraArgs of [["--force-device-scale-factor=1.5"], ["--force-device-scale-factor", "1.5"]]) {
    const args = buildLaunchArgs({
      profile: p,
      fpFile: "/tmp/fp.json",
      udd: "/tmp/udd",
      opts: { extraArgs },
      useRealScreen: false,
      useRealGpu: false,
      webrtcMode: "auto",
    });
    assert.equal(
      args.filter((a) => a === "--force-device-scale-factor" || a.startsWith("--force-device-scale-factor=")).length,
      1,
    );
    assert.equal(args.includes("--force-device-scale-factor=2"), false);
  }
});

test("engineConfig omits media_devices on same-OS desktop unless customized, and keeps it on cross-OS/mobile", () => {
  const md = { audio_input_count: 1, audio_output_count: 1, video_input_count: 1 };

  // Same-OS desktop without _meta.media_devices_custom omits media_devices (source stays intact).
  const winSame = {
    navigator: { platform: "Win32" },
    media_devices: { ...md },
  };
  const winOut = engineConfig(winSame, "Windows");
  assert.equal("media_devices" in winOut, false);
  assert.deepEqual(winSame.media_devices, md, "source config must not be mutated");

  // Same-OS desktop with _meta.media_devices_custom === true preserves media_devices.
  const winCustom = {
    _meta: { media_devices_custom: true },
    navigator: { platform: "Windows" },
    media_devices: { ...md },
  };
  const winCustomOut = engineConfig(winCustom, "Windows");
  assert.equal("_meta" in winCustomOut, false);
  assert.deepEqual(winCustomOut.media_devices, md);

  // Cross-OS desktop preserves media_devices.
  const macOnWin = {
    navigator: { platform: "MacIntel" },
    media_devices: { ...md },
  };
  assert.deepEqual(engineConfig(macOnWin, "Windows").media_devices, md);
  assert.equal("media_devices" in engineConfig(macOnWin, "macOS"), false);

  // Mobile/Android profile preserves media_devices even on Linux/Windows hosts.
  const android = {
    navigator: { platform: "Linux armv81", user_agent: "Mozilla/5.0 (Linux; Android 14; Pixel 8)" },
    client_hints: { mobile: true, platform: "Android" },
    media_devices: { ...md },
  };
  assert.deepEqual(engineConfig(android, "Linux").media_devices, md);
  assert.deepEqual(engineConfig(android, "Windows").media_devices, md);
});

test("hostScreenSize and hostScreenScale return DPI-aware CSS dimensions on Windows", () => {
  if (process.platform !== "win32") return;
  const size = hostScreenSize();
  const scale = hostScreenScale();
  assert.ok(size !== null && size[0] > 0 && size[1] > 0, `unexpected hostScreenSize: ${JSON.stringify(size)}`);
  assert.ok(scale !== null && Number.isFinite(scale) && scale > 0, `unexpected hostScreenScale: ${scale}`);
});
