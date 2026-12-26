// Anti-bot parity tests: TZ env syncing, landscape --window-size with --shardx-real-screen,
// fillWindowFromScreen, realGpu passthrough, createProfile defaults + macOS hw lookup,
// desktop Linux webauthn.uvpa=false, proxy auto-resolve fail-closed, x86 core ceiling.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  Profile,
  ShardX,
  applyScreenStrategyWithHost,
  buildBrowserEnv,
  buildLaunchArgs,
  fillWindowFromScreen,
  hostSpec,
  parseProxy,
  randomizeHardware,
  realScreenWindowSize,
  resolveAutoFields,
  validIanaTimezone,
  x86CoresFor,
} from "../dist/index.js";
import { adoptLibraryFields } from "../dist/profile.js";

test("validIanaTimezone accepts concrete IANA zones and rejects auto/empty/malformed", () => {
  for (const ok of ["America/Chicago", "Asia/Ho_Chi_Minh", "America/Argentina/Buenos_Aires", "Etc/GMT+5", "UTC", "GMT"]) {
    assert.equal(validIanaTimezone(ok), true, ok);
  }
  for (const bad of ["", "   ", "auto", "AUTO", "EST", "../etc/passwd", "/America/Chicago", "America/", "America/New York", null, 42]) {
    assert.equal(validIanaTimezone(bad), false, String(bad));
  }
});

test("buildBrowserEnv sets TZ from resolved timezone unless caller supplied TZ", () => {
  const env = buildBrowserEnv({ timezone: "America/Chicago" }, { PATH: "/usr/bin", TZ: "UTC" });
  assert.equal(env.TZ, "America/Chicago");

  const custom = buildBrowserEnv({ timezone: "America/Chicago" }, { TZ: "UTC" }, { TZ: "Europe/London" });
  assert.equal(custom.TZ, "Europe/London");

  const autoEnv = buildBrowserEnv({ timezone: "auto" }, { TZ: "UTC" });
  assert.equal(autoEnv.TZ, "UTC");

  const invalidEnv = buildBrowserEnv({ timezone: "not a tz" }, {});
  assert.equal(invalidEnv.TZ, undefined);
});

test("fillWindowFromScreen derives fitted landscape window and realScreenWindowSize reads it", () => {
  const cfg = {
    navigator: { platform: "Linux", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1080 },
    window: { keep_focus: true },
  };
  assert.equal(fillWindowFromScreen(cfg), true);
  assert.deepEqual(cfg.window, {
    keep_focus: true,
    outer_width: 1920,
    outer_height: 1078,
    inner_width: 1920,
    inner_height: 991,
  });
  assert.equal(fillWindowFromScreen(cfg), false, "already populated window stays");
  assert.deepEqual(realScreenWindowSize(cfg), [1920, 1078]);

  // Fallback to screen when window is absent.
  assert.deepEqual(realScreenWindowSize({ screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1040 } }), [1920, 1038]);

  // applyScreenStrategyWithHost reports whether a real host screen was applied.
  assert.equal(applyScreenStrategyWithHost(structuredClone(cfg), "use_host", [1920, 1080], 1), true);
  assert.equal(applyScreenStrategyWithHost(structuredClone(cfg), "use_host", null, null), false);
  assert.equal(applyScreenStrategyWithHost(structuredClone(cfg), "profile", [1920, 1080], 1), false);
});

test("buildLaunchArgs pairs --shardx-real-screen with --window-size, adds --ozone-platform=x11, drops --restore-last-session, respects realGpu", () => {
  const win = new Profile({
    navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
    screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1032 },
    window: { outer_width: 1920, outer_height: 1031, inner_width: 1920, inner_height: 944 },
    webgl: { vendor: "Google Inc. (NVIDIA)", renderer: "ANGLE (NVIDIA)" },
    webgpu: { vendor: "nvidia", limits: { maxBufferSize: 1024 } },
  }, "p1");

  const args = buildLaunchArgs({
    profile: win,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: {},
    useRealScreen: true,
    useRealGpu: false,
    webrtcMode: "auto",
    x11: true,
  });
  assert.ok(args.includes("--shardx-real-screen"));
  assert.ok(args.includes("--window-size=1920,1031"));
  assert.ok(args.includes("--ozone-platform=x11"));
  assert.ok(args.includes("--hide-crash-restore-bubble"));
  assert.ok(!args.includes("--restore-last-session"));
  assert.ok(!args.includes("--disable-features=WebGPUService"));
  assert.ok(!args.includes("--disable-features=WebGPU"));
  assert.ok(args.includes("--shardx-camera"));

  // Caller extraArgs override avoids duplicate --window-size / --ozone-platform.
  const customArgs = buildLaunchArgs({
    profile: win,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: { extraArgs: ["--window-size=1280,720", "--ozone-platform=wayland"] },
    useRealScreen: true,
    useRealGpu: false,
    webrtcMode: "auto",
    x11: true,
  });
  assert.equal(customArgs.filter((a) => a.startsWith("--window-size")).length, 1);
  assert.equal(customArgs.filter((a) => a.startsWith("--ozone-platform")).length, 1);

  // useRealScreen=false omits --shardx-real-screen and --window-size.
  const noHostArgs = buildLaunchArgs({
    profile: win,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: {},
    useRealScreen: false,
    useRealGpu: false,
    webrtcMode: "auto",
    x11: false,
  });
  assert.ok(!noHostArgs.includes("--shardx-real-screen"));
  assert.ok(!noHostArgs.some((a) => a.startsWith("--window-size")));
  assert.ok(!noHostArgs.includes("--ozone-platform=x11"));

  // useRealGpu strips webgl/webgpu, sets _meta.real_gpu, and skips --disable-features=WebGPUService.
  win.useRealGpu();
  assert.equal(win.usesRealGpu, true);
  assert.equal("webgl" in win.config, false);
  assert.equal("webgpu" in win.config, false);
  assert.equal(win.hasWebGPU, false);
  const realGpuArgs = buildLaunchArgs({
    profile: win,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: {},
    useRealScreen: false,
    useRealGpu: true,
    webrtcMode: "auto",
  });
  assert.ok(!realGpuArgs.includes("--disable-features=WebGPUService"));
  assert.ok(!realGpuArgs.includes("--disable-features=WebGPU"));

  // Without realGpu, a Windows profile lacking webgpu gets --disable-features=WebGPUService.
  const noGpuWin = new Profile({
    navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
  }, "p2");
  const disabledWgpuArgs = buildLaunchArgs({
    profile: noGpuWin,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: { cdp: false },
    useRealScreen: false,
    useRealGpu: false,
    webrtcMode: "auto",
  });
  assert.ok(disabledWgpuArgs.includes("--disable-features=WebGPUService"));
  assert.ok(!disabledWgpuArgs.includes("--disable-features=WebGPU"));
  assert.ok(!disabledWgpuArgs.includes("--remote-debugging-port=0"));
  assert.ok(!disabledWgpuArgs.includes("--shardx-automation"));

  const cdpArgs = buildLaunchArgs({
    profile: noGpuWin,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: { cdp: true, camera: false },
    useRealScreen: false,
    useRealGpu: false,
    webrtcMode: "auto",
  });
  assert.ok(cdpArgs.includes("--remote-debugging-port=0"));
  assert.ok(!cdpArgs.includes("--remote-allow-origins=*"));
  assert.ok(cdpArgs.includes("--shardx-automation"));
  assert.ok(!cdpArgs.includes("--shardx-camera"));
  assert.ok(!cdpArgs.includes("--hide-crash-restore-bubble"));

  // Operator extraArgs `--disable-features=...` merges WebGPUService instead of clobbering it.
  const mergedArgs = buildLaunchArgs({
    profile: noGpuWin,
    fpFile: "/tmp/fp.json",
    udd: "/tmp/udd",
    opts: { extraArgs: ["--disable-features=TranslateUI"] },
    useRealScreen: false,
    useRealGpu: false,
    webrtcMode: "auto",
  });
  assert.deepEqual(
    mergedArgs.filter((a) => a.startsWith("--disable-features=")),
    ["--disable-features=TranslateUI,WebGPUService"],
  );
});

test("adoptLibraryFields forces webauthn.uvpa = false on desktop Linux only", () => {
  const lib = mkdtempSync(join(tmpdir(), "shardx-uvpa-"));
  const linux = {
    navigator: { platform: "Linux", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    webauthn: { uvpa: true },
  };
  adoptLibraryFields(linux, lib);
  assert.equal(linux.webauthn.uvpa, false);

  const linuxBare = { navigator: { platform: "Linux" } };
  adoptLibraryFields(linuxBare, lib);
  assert.deepEqual(linuxBare.webauthn, { uvpa: false });

  const win = { navigator: { platform: "Windows" }, webauthn: { uvpa: true } };
  adoptLibraryFields(win, lib);
  assert.equal(win.webauthn.uvpa, true);

  const phone = {
    navigator: { platform: "Linux armv81", user_agent: "Mozilla/5.0 (Linux; Android 14; K) Mobile" },
    client_hints: { mobile: true },
    webauthn: { uvpa: true },
  };
  adoptLibraryFields(phone, lib);
  assert.equal(phone.webauthn.uvpa, true);
});

test("resolveAutoFields fails closed to UTC/en-US when proxy geo fails without direct fallback", async () => {
  const calls = [];
  const cfg = {
    timezone: "auto",
    icu_locale: "pl-PL",
    navigator: { language: "auto" },
    geolocation: { mode: "auto" },
  };
  const proxy = parseProxy("http://127.0.0.1:9999");
  const geo = await resolveAutoFields(cfg, proxy, async (p) => {
    calls.push(p);
    throw new Error("proxy down");
  });
  assert.equal(geo, null);
  assert.equal(calls.length, 1, "must NOT retry with null (direct IP)");
  assert.equal(calls[0], proxy);
  assert.equal(cfg.timezone, "UTC");
  assert.equal(cfg.navigator.language, "en-US");
  assert.equal(cfg.icu_locale, "en-US");
  assert.equal("geolocation" in cfg, false);

  // Equator / prime meridian coords with one zero coordinate are preserved.
  const eqCfg = { timezone: "auto", navigator: { language: "auto" }, geolocation: { mode: "auto" } };
  await resolveAutoFields(eqCfg, proxy, async () => ({
    ip: "1.2.3.4",
    country: "UK",
    countryCode: "GB",
    region: "",
    city: "London",
    isp: "",
    timezone: "Europe/London",
    latitude: 51.5,
    longitude: 0,
    provider: "mock",
  }));
  assert.deepEqual(eqCfg.geolocation, { mode: "manual", latitude: 51.5, longitude: 0, accuracy: 50 });
});

test("x86CoresFor never exceeds host cores when host >= 4 and randomizeHardware matches macOS via _meta.gpu_preset_id", () => {
  for (const host of [4, 5, 6, 8, 12, 16, 24, 32, 64]) {
    for (let i = 0; i < 100; i++) {
      const c = x86CoresFor(host);
      assert.ok(c >= 4 && c <= host, `host=${host} got=${c}`);
    }
  }
  for (const host of [1, 2, 3]) {
    for (let i = 0; i < 20; i++) {
      assert.equal(x86CoresFor(host), 4);
    }
  }

  // UUID profileId still finds MAC_HW_CONFIGS via _meta.gpu_preset_id.
  const macCfg = {
    _meta: { gpu_preset_id: "mac-m4-mbp14" },
    navigator: { platform: "macOS", hardware_concurrency: 99, device_memory: 99 },
  };
  randomizeHardware(macCfg, "deadbeef0123456789abcdef01234567");
  assert.equal(macCfg.navigator.hardware_concurrency, 10);
  assert.ok([16, 32].includes(macCfg.navigator.device_memory));
});

test("createProfile sets auto tz/lang/geo, records _meta.gpu_preset_id, randomizes macOS hw, and supports realGpu", async () => {
  const root = mkdtempSync(join(tmpdir(), "shardx-create-"));
  const cacheDir = join(root, "cache");
  const profilesDir = join(root, "profiles");
  const spec = hostSpec();
  const binPath = join(cacheDir, ...spec.binarySubpath);
  mkdirSync(join(binPath, ".."), { recursive: true });
  writeFileSync(binPath, "#!/bin/sh\n");
  const fpDir = join(cacheDir, "fingerprints");
  mkdirSync(fpDir, { recursive: true });
  writeFileSync(join(fpDir, "mac-m4-mbp14.json"), JSON.stringify({
    name: "mac-m4-mbp14",
    timezone: "Europe/Warsaw",
    icu_locale: "pl-PL",
    navigator: {
      platform: "macOS",
      language: "pl-PL",
      accept_language: "pl-PL,pl;q=0.9",
      languages: ["pl-PL", "pl"],
      hardware_concurrency: 99,
      device_memory: 99,
    },
    webgl: { vendor: "Google Inc. (Apple)", renderer: "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)" },
    webgpu: { vendor: "apple", limits: { maxBufferSize: 1024 } },
  }));

  const sdk = new ShardX({ cacheDir, profilesDir });
  // Avoid network manifest check during unit test.
  sdk.runtime.install = async () => {};

  const p = await sdk.createProfile("mac-m4-mbp14", { realGpu: true });
  assert.equal(p.config.timezone, "auto");
  assert.equal(p.config.icu_locale, null);
  assert.deepEqual(p.config.geolocation, { mode: "auto" });
  assert.equal(p.config.navigator.language, "auto");
  assert.equal("accept_language" in p.config.navigator, false);
  assert.equal("languages" in p.config.navigator, false);
  assert.equal(p.config._meta.gpu_preset_id, "mac-m4-mbp14");
  assert.equal(p.config.navigator.hardware_concurrency, 10);
  assert.ok([16, 32].includes(p.config.navigator.device_memory));
  assert.equal(p.usesRealGpu, true);
  assert.equal("webgl" in p.config, false);
  assert.equal("webgpu" in p.config, false);
});
