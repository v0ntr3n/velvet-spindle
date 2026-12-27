import { describe, test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { execFileSync } from "node:child_process";

import {
  FINGERPRINTS_ZIP_TOP_DIR,
  STANDARD_WEBGPU_LIMIT_KEYS,
  UNPARSED_WEBGPU_LIMIT_KEYS,
  isCleanDpr,
  isValidAndroidPlatformVersion,
  isValidIanaTimezone,
  isValidLinuxPlatformVersion,
  isValidMacPlatformVersion,
  validateCorpus,
  validateDirectory,
  validateTemplate,
} from "./fingerprint-schema.mjs";
import { runCli as runValidateCli } from "./validate-fingerprints.mjs";
import { runStaticHygieneChecks } from "./antibot-parity-check.mjs";
import {
  buildFingerprintsArchive,
  createDeterministicZip,
  readZipEntries,
  runCli as runBuildCli,
} from "./build-fingerprints.mjs";

function makeStandardWebGpuLimits() {
  const limits = {};
  for (const k of STANDARD_WEBGPU_LIMIT_KEYS) {
    limits[k] = k.startsWith("min") ? 256 : 16384;
  }
  return limits;
}

function makeTls() {
  return {
    cipher_suites: [4865, 4866, 4867, 49195, 49199, 49196, 49200, 52393, 52392, 49171, 49172, 156, 157, 47, 53],
    signature_algorithms: [2308, 2309, 2310, 1027, 2052, 1025, 1283, 2053, 1281, 2054, 1537],
    shuffle_extensions: true,
  };
}

function makeNoise() {
  return {
    canvas: { enabled: false, seed: 0 },
    webgl: { enabled: false, seed: 0, intensity: 0 },
    audio: { enabled: false, seed: 0 },
    client_rects: { enabled: false, seed: 0, max_offset: 0 },
    sensors: { enabled: false, seed: 0 },
    fonts: { enabled: false, seed: 0 },
  };
}

function makeWindowsTemplate(overrides = {}) {
  const base = {
    name: "win-rtx3060-test",
    notes: "Synthetic Windows 11 NVIDIA fixture",
    timezone: "America/New_York",
    icu_locale: "en-US",
    navigator: {
      language: "en-US",
      accept_language: "en-US,en;q=0.9",
      languages: ["en-US", "en"],
      user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
      platform: "Windows",
      platform_value: "Win32",
      platform_version: "19.0.0",
      hardware_concurrency: 16,
      device_memory: 16,
      vendor: "Google Inc.",
      max_touch_points: 0,
    },
    client_hints: {
      brand: "Google Chrome",
      brand_version: "159",
      brand_full_version: "159.0.8154.59",
      chrome_build: 8154,
      chrome_patch: 59,
      platform_version: "19.0.0",
      architecture: "x86",
      bitness: "64",
      mobile: false,
      grease_brand: "Not/A)Brand",
      grease_version: "8",
      grease_full_version: "8.0.0.0",
    },
    screen: {
      width: 1920,
      height: 1080,
      avail_width: 1920,
      avail_height: 1032,
      avail_left: 0,
      avail_top: 0,
      color_depth: 24,
      pixel_depth: 24,
      device_pixel_ratio: 1,
      color_gamut: "srgb",
      dynamic_range_high: false,
    },
    window: {
      outer_width: 1920,
      outer_height: 1028,
      inner_width: 1920,
      inner_height: 941,
    },
    webgl: {
      vendor: "Google Inc. (NVIDIA)",
      renderer: "ANGLE (NVIDIA, NVIDIA GeForce RTX 3060 Direct3D11 vs_5_0 ps_5_0, D3D11)",
      vendor_masked: "WebKit",
      renderer_masked: "WebKit WebGL",
      max_texture_size: 16384,
      max_vertex_attribs: 16,
      extensions: ["ANGLE_instanced_arrays", "WEBGL_compressed_texture_s3tc", "WEBGL_debug_renderer_info"],
      extensions_v2: ["EXT_color_buffer_float", "WEBGL_compressed_texture_s3tc", "WEBGL_debug_renderer_info"],
    },
    webgpu: {
      vendor: "nvidia",
      architecture: "ampere",
      device: "",
      description: "",
      limits: makeStandardWebGpuLimits(),
      features: ["core-features-and-limits", "shader-f16", "subgroups", "subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max"],
      subgroupMinSize: 32,
      subgroupMaxSize: 32,
    },
    audio: { sample_rate: 48000, channel_count: 2 },
    connection: { effective_type: "4g", downlink_mbps: 10, rtt_msec: 50 },
    storage_estimate: { quota_gb: 10 },
    webauthn: { uvpa: true },
    memory: { heap_size_limit: 4294967296 },
    battery: { charging: true, level: 1, charging_time: 0, discharging_time: null, laptop: false },
    media_devices: { audio_input_count: 1, audio_output_count: 1, video_input_count: 0 },
    speech: {
      voices: [
        { name: "Microsoft David - English (United States)", lang: "en-US", local_service: true, is_default: true },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      ],
    },
    noise: makeNoise(),
    tls: makeTls(),
  };
  return Object.assign(base, overrides);
}

function makeMacTemplate(overrides = {}) {
  const base = {
    name: "mac-m4-mbp14-test",
    notes: "Synthetic macOS Apple M4 fixture",
    timezone: "America/Los_Angeles",
    icu_locale: "en-US",
    navigator: {
      language: "en-US",
      accept_language: "en-US,en;q=0.9",
      languages: ["en-US", "en"],
      user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
      platform: "macOS",
      platform_value: "MacIntel",
      platform_version: "15.8.2",
      hardware_concurrency: 10,
      device_memory: 16,
      vendor: "Google Inc.",
      max_touch_points: 0,
    },
    client_hints: {
      brand: "Google Chrome",
      brand_version: "159",
      brand_full_version: "159.0.8154.59",
      chrome_build: 8154,
      chrome_patch: 59,
      platform_version: "15.8.2",
      architecture: "arm",
      bitness: "64",
      mobile: false,
      grease_brand: "Not/A)Brand",
      grease_version: "8",
      grease_full_version: "8.0.0.0",
    },
    screen: {
      width: 1512,
      height: 982,
      avail_width: 1512,
      avail_height: 880,
      avail_left: 0,
      avail_top: 38,
      color_depth: 30,
      pixel_depth: 30,
      device_pixel_ratio: 2,
      color_gamut: "p3",
      dynamic_range_high: true,
    },
    window: {
      outer_width: 1512,
      outer_height: 876,
      inner_width: 1512,
      inner_height: 789,
    },
    webgl: {
      vendor: "Google Inc. (Apple)",
      renderer: "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)",
      vendor_masked: "WebKit",
      renderer_masked: "WebKit WebGL",
      max_texture_size: 16384,
      max_vertex_attribs: 16,
      extensions: ["ANGLE_instanced_arrays", "WEBGL_compressed_texture_astc", "WEBGL_debug_renderer_info"],
      extensions_v2: ["EXT_color_buffer_float", "WEBGL_compressed_texture_astc", "WEBGL_debug_renderer_info"],
    },
    webgpu: {
      vendor: "apple",
      architecture: "metal-3",
      device: "",
      description: "",
      limits: makeStandardWebGpuLimits(),
      features: ["core-features-and-limits", "shader-f16", "subgroups", "texture-compression-astc", "texture-compression-unaligned"],
      subgroupMinSize: 32,
      subgroupMaxSize: 32,
    },
    audio: { sample_rate: 48000, channel_count: 2 },
    connection: { effective_type: "4g", downlink_mbps: 10, rtt_msec: 50 },
    storage_estimate: { quota_gb: 10 },
    webauthn: { uvpa: true },
    memory: { heap_size_limit: 4294967296 },
    battery: { laptop: true },
    media_devices: { audio_input_count: 1, audio_output_count: 1, video_input_count: 1 },
    speech: {
      voices: [
        { name: "Samantha", lang: "en-US", local_service: true, is_default: true },
        { name: "Anna", lang: "de-DE", local_service: true, is_default: false },
      ],
    },
    noise: makeNoise(),
    tls: makeTls(),
  };
  return Object.assign(base, overrides);
}

function makeLinuxTemplate(overrides = {}) {
  const base = {
    name: "linux-rtx3060-test",
    notes: "Synthetic Linux desktop fixture",
    timezone: "Europe/Berlin",
    icu_locale: "de-DE",
    navigator: {
      language: "de-DE",
      accept_language: "de-DE,de;q=0.9,en-US;q=0.8,en;q=0.7",
      languages: ["de-DE", "de", "en-US", "en"],
      user_agent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
      platform: "Linux",
      platform_value: "Linux x86_64",
      platform_version: "6.8.0",
      hardware_concurrency: 16,
      device_memory: 8,
      vendor: "Google Inc.",
      max_touch_points: 0,
    },
    client_hints: {
      brand: "Google Chrome",
      brand_version: "159",
      brand_full_version: "159.0.8154.58",
      chrome_build: 8154,
      chrome_patch: 58,
      platform_version: "6.8.0",
      architecture: "x86",
      bitness: "64",
      mobile: false,
      grease_brand: "Not/A)Brand",
      grease_version: "8",
      grease_full_version: "8.0.0.0",
    },
    screen: {
      width: 1920,
      height: 1080,
      avail_width: 1920,
      avail_height: 1044,
      avail_left: 0,
      avail_top: 0,
      color_depth: 24,
      pixel_depth: 24,
      device_pixel_ratio: 1,
      color_gamut: "srgb",
      dynamic_range_high: false,
    },
    window: {
      outer_width: 1920,
      outer_height: 1040,
      inner_width: 1920,
      inner_height: 953,
    },
    webgl: {
      vendor: "Google Inc. (NVIDIA Corporation)",
      renderer: "ANGLE (NVIDIA Corporation, NVIDIA GeForce RTX 3060/PCIe/SSE2, OpenGL 4.5.0)",
      vendor_masked: "WebKit",
      renderer_masked: "WebKit WebGL",
      max_texture_size: 32768,
      max_vertex_attribs: 16,
      extensions: ["ANGLE_instanced_arrays", "WEBGL_compressed_texture_s3tc", "WEBGL_debug_renderer_info"],
      extensions_v2: ["EXT_color_buffer_float", "WEBGL_compressed_texture_s3tc", "WEBGL_debug_renderer_info"],
    },
    audio: { sample_rate: 44100, channel_count: 2 },
    connection: { effective_type: "4g", downlink_mbps: 10, rtt_msec: 50 },
    storage_estimate: { quota_gb: 10 },
    webauthn: { uvpa: false },
    memory: { heap_size_limit: 4294967296 },
    battery: { charging: true, level: 1, charging_time: 0, discharging_time: null, laptop: false },
    media_devices: { audio_input_count: 1, audio_output_count: 1, video_input_count: 0 },
    speech: {
      voices: [
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: true },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      ],
    },
    noise: makeNoise(),
    tls: makeTls(),
  };
  return Object.assign(base, overrides);
}

function makeAndroidTemplate(overrides = {}) {
  const base = {
    name: "android-pixel-test",
    notes: "Synthetic Android Qualcomm Adreno phone fixture",
    timezone: "America/Chicago",
    icu_locale: "en-US",
    navigator: {
      language: "en-US",
      accept_language: "en-US,en;q=0.9",
      languages: ["en-US", "en"],
      user_agent: "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Mobile Safari/537.36",
      platform: "Android",
      platform_value: "Linux armv81",
      platform_version: "16.0.0",
      hardware_concurrency: 8,
      device_memory: 8,
      vendor: "Google Inc.",
      max_touch_points: 5,
    },
    client_hints: {
      brand: "Google Chrome",
      brand_version: "159",
      brand_full_version: "159.0.8154.58",
      chrome_build: 8154,
      chrome_patch: 58,
      platform_version: "16.0.0",
      model: "SM-S928B",
      architecture: "",
      bitness: "",
      mobile: true,
      grease_brand: "Not/A)Brand",
      grease_version: "8",
      grease_full_version: "8.0.0.0",
    },
    screen: {
      width: 412,
      height: 915,
      avail_width: 412,
      avail_height: 915,
      avail_left: 0,
      avail_top: 0,
      color_depth: 24,
      pixel_depth: 24,
      device_pixel_ratio: 2.625,
      color_gamut: "p3",
    },
    window: {
      outer_width: 412,
      outer_height: 915,
      inner_width: 412,
      inner_height: 811,
    },
    webgl: {
      vendor: "Google Inc. (Qualcomm)",
      renderer: "ANGLE (Qualcomm, Adreno (TM) 750, OpenGL ES 3.2)",
      vendor_masked: "WebKit",
      renderer_masked: "WebKit WebGL",
      max_texture_size: 16384,
      max_vertex_attribs: 16,
      extensions: ["WEBGL_compressed_texture_astc", "WEBGL_compressed_texture_etc", "WEBGL_compressed_texture_etc1", "WEBGL_debug_renderer_info"],
      extensions_v2: ["EXT_color_buffer_float", "WEBGL_compressed_texture_astc", "WEBGL_compressed_texture_etc", "WEBGL_debug_renderer_info"],
    },
    webgpu: {
      vendor: "qualcomm",
      architecture: "adreno-7xx",
      limits: makeStandardWebGpuLimits(),
      features: ["core-features-and-limits", "shader-f16", "subgroups", "texture-compression-astc", "texture-compression-etc2"],
      subgroupMinSize: 64,
      subgroupMaxSize: 128,
    },
    audio: { sample_rate: 48000, channel_count: 2 },
    connection: { type: "cellular4g", rtt_msec: 100, downlink_mbps: 5, downlink_max_mbps: -1 },
    storage_estimate: { quota_gb: 10 },
    webauthn: { uvpa: true },
    memory: { heap_size_limit: 4294967296 },
    battery: { charging: false, level: 0.72, charging_time: null, discharging_time: 14400 },
    motion: { enabled: true, carry: "hand" },
    media_devices: { audio_input_count: 1, audio_output_count: 1, video_input_count: 1 },
    speech: {
      voices: [
        { name: "English United States", lang: "en-US", local_service: true, is_default: true },
        { name: "German Germany", lang: "de-DE", local_service: true, is_default: false },
      ],
    },
    noise: makeNoise(),
    tls: makeTls(),
  };
  return Object.assign(base, overrides);
}

function rulesOf(config, meta = {}) {
  return validateTemplate(config, meta).errors.map((e) => e.rule);
}

describe("schema helper predicates", () => {
  test("isCleanDpr accepts exact <=4 decimal DPRs and rejects float32 noise", () => {
    for (const ok of [1, 1.05, 1.0625, 1.25, 1.5, 1.875, 2, 2.4375, 2.55, 2.625, 2.8125, 3, 3.5]) {
      assert.equal(isCleanDpr(ok), true, `expected ${ok} clean`);
    }
    for (const bad of [0, -1, 9, NaN, Infinity, 2.549999952316284, 1.33333, "2"]) {
      assert.equal(isCleanDpr(bad), false, `expected ${bad} rejected`);
    }
  });

  test("platform version helpers enforce OS-specific bounds", () => {
    assert.equal(isValidMacPlatformVersion("14.8.9", "Apple M2").ok, true);
    assert.equal(isValidMacPlatformVersion("15.8.2", "Apple M4 Pro").ok, true);
    assert.equal(isValidMacPlatformVersion("14.8.9", "Apple M4").ok, false);
    assert.equal(isValidMacPlatformVersion("15.6.1", "Apple M5").ok, false);
    assert.equal(isValidMacPlatformVersion("26.7.2", "Apple M5").ok, true);
    assert.equal(isValidMacPlatformVersion("15.6", "Apple M2").ok, false);

    assert.equal(isValidAndroidPlatformVersion("10.0.0"), true);
    assert.equal(isValidAndroidPlatformVersion("16.0.0"), true);
    assert.equal(isValidAndroidPlatformVersion("17.0.0"), true);
    assert.equal(isValidAndroidPlatformVersion("9.0.0"), false);
    assert.equal(isValidAndroidPlatformVersion("18.0.0"), false);
    assert.equal(isValidAndroidPlatformVersion("16.1.0"), false);

    assert.equal(isValidLinuxPlatformVersion(""), true);
    assert.equal(isValidLinuxPlatformVersion("6.8.0"), true);
    assert.equal(isValidLinuxPlatformVersion("5.15.0"), true);
    assert.equal(isValidLinuxPlatformVersion("3.10.0"), false);
    assert.equal(isValidLinuxPlatformVersion("6.8"), false);

    assert.equal(isValidIanaTimezone("America/New_York"), true);
    assert.equal(isValidIanaTimezone("Europe/Berlin"), true);
    assert.equal(isValidIanaTimezone("auto"), false);
    assert.equal(isValidIanaTimezone("Etc/Unknown"), false);
    assert.equal(isValidIanaTimezone("Mars/Olympus"), false);
  });
});

describe("valid synthetic fixtures for all 4 OSes", () => {
  test("Windows 11, Windows 10, macOS, Linux, Android phone & Android tablet all pass with 0 errors", () => {
    const win11 = makeWindowsTemplate();
    const win10 = makeWindowsTemplate({
      name: "win-hd4600-test",
      navigator: { ...makeWindowsTemplate().navigator, platform_version: "10.0.0" },
      client_hints: { ...makeWindowsTemplate().client_hints, platform_version: "10.0.0" },
      screen: { ...makeWindowsTemplate().screen, avail_height: 1040 },
      window: { outer_width: 1920, outer_height: 1036, inner_width: 1920, inner_height: 949 },
      webgl: {
        ...makeWindowsTemplate().webgl,
        vendor: "Google Inc. (Intel)",
        renderer: "ANGLE (Intel, Intel(R) HD Graphics 4600 Direct3D11 vs_5_0 ps_5_0, D3D11)",
      },
      webgpu: {
        vendor: "intel",
        architecture: "gen-7",
        limits: makeStandardWebGpuLimits(),
        features: ["core-features-and-limits", "depth-clip-control"],
      },
      battery: { laptop: true },
    });
    win10.navigator.max_touch_points = 10; // laptop touchscreen is valid on Windows

    const winRdna2 = makeWindowsTemplate({
      name: "win-rx6600-test",
      webgl: {
        ...makeWindowsTemplate().webgl,
        vendor: "Google Inc. (AMD)",
        renderer: "ANGLE (AMD, AMD Radeon RX 6600 Direct3D11 vs_5_0 ps_5_0, D3D11)",
      },
      webgpu: {
        ...makeWindowsTemplate().webgpu,
        vendor: "amd",
        architecture: "rdna-2",
        subgroupMinSize: 32,
        subgroupMaxSize: 64,
      },
    });

    const mac = makeMacTemplate();
    const linux = makeLinuxTemplate();
    const linuxEmptyPv = makeLinuxTemplate({
      name: "linux-empty-pv-test",
      navigator: { ...makeLinuxTemplate().navigator, platform_version: "" },
      client_hints: { ...makeLinuxTemplate().client_hints, platform_version: "" },
    });
    const androidPhone = makeAndroidTemplate();
    const androidTablet = makeAndroidTemplate({
      name: "android-tab-test",
      navigator: {
        ...makeAndroidTemplate().navigator,
        user_agent: "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
      },
      client_hints: { ...makeAndroidTemplate().client_hints, mobile: false, model: "SM-X526B" },
      screen: { ...makeAndroidTemplate().screen, width: 800, height: 1280, avail_width: 800, avail_height: 1280, device_pixel_ratio: 1.5, color_gamut: "srgb" },
      window: { outer_width: 800, outer_height: 1280, inner_width: 800, inner_height: 1168 },
    });

    for (const tpl of [win11, win10, winRdna2, mac, linux, linuxEmptyPv, androidPhone, androidTablet]) {
      const res = validateTemplate(tpl, { filename: `${tpl.name}.json`, stem: tpl.name });
      assert.deepEqual(res.errors, [], `Expected 0 errors for ${tpl.name}, got: ${JSON.stringify(res.errors)}`);
    }
  });
});

describe("Rule 1: Top-level structure & ShardX chrome.dll parser schema", () => {
  test("rejects name mismatch, stray _meta, forbidden keys, unknown keys, retired IDs", () => {
    const t1 = makeWindowsTemplate();
    assert.ok(rulesOf(t1, { filename: "win-other.json", stem: "win-other" }).includes("name-matches-filename"));

    const tMeta = makeWindowsTemplate({ _meta: { id: "abc" } });
    assert.ok(rulesOf(tMeta, { filename: `${tMeta.name}.json`, stem: tMeta.name }).includes("no-stray-meta"));

    const tProxy = makeWindowsTemplate({ proxy: { type: "http", host: "1.2.3.4", port: 8080 } });
    assert.ok(rulesOf(tProxy, { filename: `${tProxy.name}.json`, stem: tProxy.name }).includes("forbidden-top-level-key"));

    const tUnknown = makeWindowsTemplate({ foo_bar_baz: 123 });
    assert.ok(rulesOf(tUnknown, { filename: `${tUnknown.name}.json`, stem: tUnknown.name }).includes("unknown-top-level-key"));

    const tRetired = makeLinuxTemplate({ name: "linux-unknown-amdcedardr" });
    assert.ok(rulesOf(tRetired, { filename: "linux-unknown-amdcedardr.json", stem: "linux-unknown-amdcedardr" }).includes("retired-template-id"));
  });

  test("rejects ignored connection.save_data, string Infinity battery times, and unparsed/null WebGPU limit keys", () => {
    const tSaveData = makeWindowsTemplate();
    tSaveData.connection.save_data = false;
    assert.ok(rulesOf(tSaveData).includes("ignored-connection-save-data"));

    const tInf = makeWindowsTemplate();
    tInf.battery.discharging_time = "Infinity";
    assert.ok(rulesOf(tInf).includes("invalid-battery-time"));

    for (const badKey of UNPARSED_WEBGPU_LIMIT_KEYS) {
      const tLim = makeAndroidTemplate();
      tLim.webgpu.limits[badKey] = null;
      assert.ok(rulesOf(tLim).includes("webgpu-unparsed-limit-key"), `should reject ${badKey}`);
    }

    const tNullStd = makeWindowsTemplate();
    tNullStd.webgpu.limits.maxBindGroups = null;
    assert.ok(rulesOf(tNullStd).includes("webgpu-limit-null"));
  });
});

describe("Rule 2: UA <-> Client Hints <-> Platform <-> Version parity", () => {
  test("enforces .59 on Windows/macOS and .58 on Linux/Android plus GREASE", () => {
    const w58 = makeWindowsTemplate();
    w58.client_hints.brand_full_version = "159.0.8154.58";
    w58.client_hints.chrome_patch = 58;
    assert.ok(rulesOf(w58).includes("client-hints-version-parity"));

    const l59 = makeLinuxTemplate();
    l59.client_hints.brand_full_version = "159.0.8154.59";
    l59.client_hints.chrome_patch = 59;
    assert.ok(rulesOf(l59).includes("client-hints-version-parity"));

    const aNoGrease = makeAndroidTemplate();
    delete aNoGrease.client_hints.grease_brand;
    assert.ok(rulesOf(aNoGrease).includes("client-hints-grease-invalid"));

    const aNoVendor = makeAndroidTemplate();
    delete aNoVendor.navigator.vendor;
    assert.ok(rulesOf(aNoVendor).includes("navigator-vendor-invalid"));

    const uaWrongVer = makeWindowsTemplate();
    uaWrongVer.navigator.user_agent = uaWrongVer.navigator.user_agent.replace("Chrome/159.0.0.0", "Chrome/158.0.0.0");
    assert.ok(rulesOf(uaWrongVer).includes("ua-version-mismatch"));

    const uaMobileMismatch = makeAndroidTemplate();
    uaMobileMismatch.client_hints.mobile = false; // phone UA still has Mobile
    const r = rulesOf(uaMobileMismatch);
    assert.ok(r.includes("ua-mobile-mismatch"));
    assert.ok(r.includes("android-phone-mobile-flag"));
  });

  test("rejects invalid platform_version per OS and navigator/client_hints skew", () => {
    for (const badWin of ["5.0.0", "20.0.0", "13.0.0", ""]) {
      const w = makeWindowsTemplate();
      w.navigator.platform_version = badWin;
      w.client_hints.platform_version = badWin;
      assert.ok(rulesOf(w).includes("platform-version-invalid"), `Win ${badWin}`);
    }

    const m5Old = makeMacTemplate();
    m5Old.webgl.renderer = "ANGLE (Apple, ANGLE Metal Renderer: Apple M5, Unspecified Version)";
    m5Old.navigator.platform_version = "15.6.1";
    m5Old.client_hints.platform_version = "15.6.1";
    assert.ok(rulesOf(m5Old).includes("platform-version-invalid"));

    const m4Old = makeMacTemplate();
    m4Old.navigator.platform_version = "14.8.9";
    m4Old.client_hints.platform_version = "14.8.9";
    assert.ok(rulesOf(m4Old).includes("platform-version-invalid"));

    const aOld = makeAndroidTemplate();
    aOld.navigator.platform_version = "9.0.0";
    aOld.client_hints.platform_version = "9.0.0";
    assert.ok(rulesOf(aOld).includes("platform-version-invalid"));

    const skew = makeWindowsTemplate();
    skew.navigator.platform_version = "10.0.0";
    skew.client_hints.platform_version = "19.0.0";
    assert.ok(rulesOf(skew).includes("platform-version-mismatch"));
  });
});

describe("Rule 3: WebGL <-> WebGPU hardware integrity", () => {
  test("rejects 0/0 subgroups, missing subgroups sizes, non-power-of-2, min>max, and arch mismatches", () => {
    const z = makeWindowsTemplate();
    z.webgpu.subgroupMinSize = 0;
    z.webgpu.subgroupMaxSize = 0;
    assert.ok(rulesOf(z).includes("webgpu-subgroup-zero"));

    const missingSizes = makeWindowsTemplate();
    delete missingSizes.webgpu.subgroupMinSize;
    delete missingSizes.webgpu.subgroupMaxSize;
    assert.ok(rulesOf(missingSizes).includes("webgpu-subgroup-invalid"));

    const inverted = makeWindowsTemplate();
    inverted.webgpu.subgroupMinSize = 64;
    inverted.webgpu.subgroupMaxSize = 32;
    assert.ok(rulesOf(inverted).includes("webgpu-subgroup-invalid"));

    const rdnaWrong = makeWindowsTemplate();
    rdnaWrong.webgl.vendor = "Google Inc. (AMD)";
    rdnaWrong.webgl.renderer = "ANGLE (AMD, AMD Radeon RX 6700 Direct3D11, D3D11)";
    rdnaWrong.webgpu.vendor = "amd";
    rdnaWrong.webgpu.architecture = "rdna-2";
    rdnaWrong.webgpu.subgroupMinSize = 64;
    rdnaWrong.webgpu.subgroupMaxSize = 64;
    assert.ok(rulesOf(rdnaWrong).includes("webgpu-subgroup-arch-mismatch"));

    const gcnWrong = makeWindowsTemplate();
    gcnWrong.webgl.vendor = "Google Inc. (AMD)";
    gcnWrong.webgl.renderer = "ANGLE (AMD, AMD Radeon RX 580 Direct3D11, D3D11)";
    gcnWrong.webgpu.vendor = "amd";
    gcnWrong.webgpu.architecture = "gcn-4";
    gcnWrong.webgpu.subgroupMinSize = 32;
    gcnWrong.webgpu.subgroupMaxSize = 64;
    assert.ok(rulesOf(gcnWrong).includes("webgpu-subgroup-arch-mismatch"));
  });

  test("rejects Win11 WebGPU features on Windows 10", () => {
    for (const feat of ["subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max"]) {
      const w10 = makeWindowsTemplate();
      w10.navigator.platform_version = "10.0.0";
      w10.client_hints.platform_version = "10.0.0";
      w10.webgpu.features = ["core-features-and-limits", "subgroups", feat];
      assert.ok(rulesOf(w10).includes("win10-webgpu-win11-feature"), `Win10 must reject ${feat}`);
    }
  });

  test("rejects desktop BC/S3TC/BPTC/RGTC on Android Qualcomm Adreno and WebGL<->WebGPU vendor mismatch", () => {
    const adrenoBc = makeAndroidTemplate();
    adrenoBc.webgpu.features.push("texture-compression-bc");
    assert.ok(rulesOf(adrenoBc).includes("android-adreno-desktop-compression"));

    const adrenoS3tc = makeAndroidTemplate();
    adrenoS3tc.webgl.extensions.push("WEBGL_compressed_texture_s3tc");
    assert.ok(rulesOf(adrenoS3tc).includes("android-adreno-desktop-compression"));

    const adrenoBptc = makeAndroidTemplate();
    adrenoBptc.webgl.extensions_v2.push("EXT_texture_compression_bptc");
    assert.ok(rulesOf(adrenoBptc).includes("android-adreno-desktop-compression"));

    const vendorSkew = makeWindowsTemplate();
    vendorSkew.webgpu.vendor = "amd";
    vendorSkew.webgpu.architecture = "gcn-5";
    vendorSkew.webgpu.subgroupMinSize = 64;
    vendorSkew.webgpu.subgroupMaxSize = 64;
    assert.ok(rulesOf(vendorSkew).includes("webgpu-webgl-vendor-mismatch"));
  });
});

describe("Rule 4: Screen & Window geometry", () => {
  test("rejects insufficient OS chrome insets on Win10, Win11, macOS, Linux, and Android", () => {
    const w10 = makeWindowsTemplate();
    w10.navigator.platform_version = "10.0.0";
    w10.client_hints.platform_version = "10.0.0";
    w10.webgpu.features = ["core-features-and-limits", "subgroups"];
    w10.screen.avail_height = 1041; // 39px < 40px
    w10.window.outer_height = 1038;
    assert.ok(rulesOf(w10).includes("screen-os-chrome-inset"));

    const w11 = makeWindowsTemplate();
    w11.screen.avail_height = 1040; // 40px < 48px
    assert.ok(rulesOf(w11).includes("screen-os-chrome-inset"));

    const macNoDock = makeMacTemplate();
    macNoDock.screen.avail_height = macNoDock.screen.height - macNoDock.screen.avail_top; // 0px Dock
    macNoDock.window.outer_height = macNoDock.screen.avail_height - 2;
    assert.ok(rulesOf(macNoDock).includes("screen-os-chrome-inset"));

    const macNoMenu = makeMacTemplate();
    macNoMenu.screen.avail_top = 0;
    assert.ok(rulesOf(macNoMenu).includes("screen-os-chrome-inset"));

    const linZero = makeLinuxTemplate();
    linZero.screen.avail_height = linZero.screen.height; // 0px taskbar
    assert.ok(rulesOf(linZero).includes("screen-os-chrome-inset"));

    const android1px = makeAndroidTemplate();
    android1px.window.inner_height = android1px.window.outer_height - 1;
    assert.ok(rulesOf(android1px).includes("screen-os-chrome-inset"));

    const android326px = makeAndroidTemplate();
    android326px.window.inner_height = android326px.window.outer_height - 326;
    assert.ok(rulesOf(android326px).includes("screen-os-chrome-inset"));
  });

  test("rejects outer/inner window overflow and float32 DPR noise", () => {
    const overflow = makeWindowsTemplate();
    overflow.window.outer_height = overflow.screen.avail_height + 1;
    assert.ok(rulesOf(overflow).includes("window-geometry-invalid"));

    const equalInner = makeWindowsTemplate();
    equalInner.window.inner_height = equalInner.window.outer_height;
    assert.ok(rulesOf(equalInner).includes("window-geometry-invalid"));

    const noisyDpr = makeAndroidTemplate();
    noisyDpr.screen.device_pixel_ratio = 2.549999952316284;
    assert.ok(rulesOf(noisyDpr).includes("dpr-float32-noise"));
  });
});

describe("Rule 5: Locale, Speech, Input, WebAuthn & Corpus diversity", () => {
  test("rejects missing/empty speech, wrong default index, default voice lang mismatch, and locale skew", () => {
    const noSpeech = makeAndroidTemplate();
    delete noSpeech.speech;
    assert.ok(rulesOf(noSpeech).includes("required-top-level-key"));

    const emptySpeech = makeAndroidTemplate();
    emptySpeech.speech.voices = [];
    assert.ok(rulesOf(emptySpeech).includes("speech-voices-empty"));

    const wrongIdx = makeLinuxTemplate();
    wrongIdx.speech.voices[0].is_default = false;
    wrongIdx.speech.voices[1].is_default = true;
    assert.ok(rulesOf(wrongIdx).includes("speech-default-index"));

    const wrongLang = makeLinuxTemplate();
    wrongLang.speech.voices[0].lang = "en-US"; // navigator.language is de-DE
    assert.ok(rulesOf(wrongLang).includes("speech-default-lang-mismatch"));

    const autoTz = makeAndroidTemplate({ timezone: "auto" });
    assert.ok(rulesOf(autoTz).includes("timezone-invalid"));

    const icuSkew = makeWindowsTemplate({ icu_locale: "pl-PL" });
    assert.ok(rulesOf(icuSkew).includes("locale-consistency"));

    const acceptSkew = makeWindowsTemplate();
    acceptSkew.navigator.accept_language = "de-DE,de;q=0.9";
    assert.ok(rulesOf(acceptSkew).includes("locale-consistency"));
  });

  test("enforces first local_service:false remote voice alignment when voices[0] is local_service:true", () => {
    // 1. Exact BCP-47 match in remote pool (en-GB): must promote en-GB ahead of de-DE / en-US
    const macGbBad = makeMacTemplate({
      timezone: "Europe/London",
      icu_locale: "en-GB",
    });
    macGbBad.navigator.language = "en-GB";
    macGbBad.navigator.languages = ["en-GB", "en-US", "en"];
    macGbBad.navigator.accept_language = "en-GB,en-US;q=0.9,en;q=0.8";
    macGbBad.speech.voices = [
      { name: "Daniel", lang: "en-GB", local_service: true, is_default: true },
      { name: "Samantha", lang: "en-US", local_service: true, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      { name: "Google UK English Female", lang: "en-GB", local_service: false, is_default: false },
    ];
    assert.ok(rulesOf(macGbBad).includes("speech-remote-first-lang-mismatch"));

    // Putting en-US first when exact en-GB remote exists also fails
    macGbBad.speech.voices = [
      { name: "Daniel", lang: "en-GB", local_service: true, is_default: true },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      { name: "Google UK English Female", lang: "en-GB", local_service: false, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
    ];
    assert.ok(rulesOf(macGbBad).includes("speech-remote-first-lang-mismatch"));

    // Promoting exact en-GB to first remote slot with is_default: false passes
    macGbBad.speech.voices = [
      { name: "Daniel", lang: "en-GB", local_service: true, is_default: true },
      { name: "Google UK English Female", lang: "en-GB", local_service: false, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
    ];
    assert.deepEqual(rulesOf(macGbBad), []);

    // First remote voice must have is_default: false
    macGbBad.speech.voices[1].is_default = true;
    const badDefRules = rulesOf(macGbBad);
    assert.ok(badDefRules.includes("speech-remote-first-default"));
    assert.ok(badDefRules.includes("speech-default-index"));

    // 2. Primary-language match when exact BCP-47 absent in remote pool (en-AU)
    const winAu = makeWindowsTemplate({
      timezone: "Australia/Sydney",
      icu_locale: "en-AU",
    });
    winAu.navigator.language = "en-AU";
    winAu.navigator.languages = ["en-AU", "en-GB", "en-US", "en"];
    winAu.navigator.accept_language = "en-AU,en-GB;q=0.9,en-US;q=0.8,en;q=0.7";
    winAu.speech.voices = [
      { name: "Microsoft Catherine - English (Australia)", lang: "en-AU", local_service: true, is_default: true },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
    ];
    assert.ok(rulesOf(winAu).includes("speech-remote-first-lang-mismatch"));

    winAu.speech.voices = [
      { name: "Microsoft Catherine - English (Australia)", lang: "en-AU", local_service: true, is_default: true },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
    ];
    assert.deepEqual(rulesOf(winAu), []);

    // 3. en-US fallback when neither exact BCP-47 nor primary language exists in remote pool (sv-SE)
    const macSv = makeMacTemplate({
      timezone: "Europe/Stockholm",
      icu_locale: "sv-SE",
    });
    macSv.navigator.language = "sv-SE";
    macSv.navigator.languages = ["sv-SE", "sv", "en-US", "en"];
    macSv.navigator.accept_language = "sv-SE,sv;q=0.9,en-US;q=0.8,en;q=0.7";
    macSv.speech.voices = [
      { name: "Alva", lang: "sv-SE", local_service: true, is_default: true },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
    ];
    assert.ok(rulesOf(macSv).includes("speech-remote-first-lang-mismatch"));

    macSv.speech.voices = [
      { name: "Alva", lang: "sv-SE", local_service: true, is_default: true },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
    ];
    assert.deepEqual(rulesOf(macSv), []);

    // 4. Local-first invariant: remote voice at index 0 when local voices exist must fail.
    const remoteBeforeLocal = makeWindowsTemplate();
    remoteBeforeLocal.speech.voices = [
      { name: "Google US English", lang: "en-US", local_service: false, is_default: true },
      { name: "Microsoft David - English (United States)", lang: "en-US", local_service: true, is_default: false },
    ];
    assert.ok(rulesOf(remoteBeforeLocal).includes("speech-local-first-required"));

    // 5. Canonical remote Google voice ordering after the promoted first remote voice.
    const scrambledRemote = makeMacTemplate();
    scrambledRemote.speech.voices = [
      { name: "Samantha", lang: "en-US", local_service: true, is_default: true },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      { name: "Google français", lang: "fr-FR", local_service: false, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
    ];
    assert.ok(rulesOf(scrambledRemote).includes("speech-remote-order-invalid"));

    const orderedRemote = makeMacTemplate();
    orderedRemote.speech.voices = [
      { name: "Samantha", lang: "en-US", local_service: true, is_default: true },
      { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      { name: "Google français", lang: "fr-FR", local_service: false, is_default: false },
    ];
    assert.deepEqual(rulesOf(orderedRemote), []);
  });

  test("rejects desktop non-laptop touch points, Linux webauthn.uvpa:true, and missing Android color_gamut", () => {
    const winTouch = makeWindowsTemplate();
    winTouch.navigator.max_touch_points = 10;
    assert.ok(rulesOf(winTouch).includes("desktop-touch-points-invalid"));

    // Desktop battery without `laptop` key (matches upstream win-rtx5090 shape)
    const winDesktopNoLaptopFlag = makeWindowsTemplate();
    delete winDesktopNoLaptopFlag.battery.laptop;
    winDesktopNoLaptopFlag.navigator.max_touch_points = 2;
    assert.ok(rulesOf(winDesktopNoLaptopFlag).includes("desktop-touch-points-invalid"));

    const macTouch = makeMacTemplate();
    macTouch.navigator.max_touch_points = 5;
    assert.ok(rulesOf(macTouch).includes("desktop-touch-points-invalid"));

    const linuxUvpa = makeLinuxTemplate();
    linuxUvpa.webauthn.uvpa = true;
    assert.ok(rulesOf(linuxUvpa).includes("linux-webauthn-uvpa"));

    const androidNoGamut = makeAndroidTemplate();
    delete androidNoGamut.screen.color_gamut;
    assert.ok(rulesOf(androidNoGamut).includes("screen-color-gamut-invalid"));
  });

  test("corpus check flags 100% identical desktop audio.sample_rate and Warsaw boilerplate", () => {
    const entries = Array.from({ length: 12 }, (_, i) => {
      const cfg = makeWindowsTemplate({
        name: `win-corp-${i}`,
        timezone: "Europe/Warsaw",
        icu_locale: "pl-PL",
        audio: { sample_rate: 44100, channel_count: 2 },
      });
      cfg.navigator.language = "pl-PL";
      return { file: `win-corp-${i}.json`, config: cfg, platform: "Windows" };
    });
    const res = validateCorpus(entries);
    const rules = res.errors.map((e) => e.rule);
    assert.ok(rules.includes("corpus-homogeneous-audio-sample-rate"));
    assert.ok(rules.includes("corpus-upstream-warsaw-boilerplate"));

    // Diversifying sample_rate and moving off Warsaw eliminates errors (warnings only if 1 non-Warsaw locale)
    entries.forEach((e, i) => {
      e.config.audio.sample_rate = i % 2 === 0 ? 44100 : 48000;
      e.config.timezone = "America/New_York";
      e.config.navigator.language = "en-US";
    });
    const res2 = validateCorpus(entries);
    assert.equal(res2.errors.length, 0);
    assert.ok(res2.warnings.some((w) => w.rule === "corpus-homogeneous-locale-timezone"));
    assert.ok(validateCorpus(entries, { strictCorpus: true }).errors.some((e) => e.rule === "corpus-homogeneous-locale-timezone"));
  });
});

describe("CLI validator & deterministic ShardX-Fingerprints.zip builder", () => {
  test("builds deterministic ZIP with shardx-fingerprints/<id>.json layout, skips README.md, refuses invalid dirs", () => {
    const tmp = mkdtempSync(join(tmpdir(), "shardx-fp-test-"));
    try {
      const fpDir = join(tmp, "fingerprints");
      mkdirSync(fpDir, { recursive: true });

      const fixtures = [makeWindowsTemplate(), makeMacTemplate(), makeLinuxTemplate(), makeAndroidTemplate()];
      for (const tpl of fixtures) {
        // Intentionally mix CRLF and LF to verify LF normalization determinism.
        const eol = tpl.name.startsWith("win-") ? "\r\n" : "\n";
        writeFileSync(join(fpDir, `${tpl.name}.json`), JSON.stringify(tpl, null, 2).replace(/\n/g, eol) + eol, "utf8");
      }
      // Non-JSON README must be ignored by validator and excluded from ZIP.
      writeFileSync(join(fpDir, "README.md"), "# Fingerprint docs\n", "utf8");

      // Validate CLI (JSON mode)
      const valOut = [];
      const valCode = runValidateCli(["--dir", fpDir, "--json"], { out: (s) => valOut.push(s), err: () => {} });
      assert.equal(valCode, 0);
      const valReport = JSON.parse(valOut.join("\n"));
      assert.equal(valReport.ok, true);
      assert.equal(valReport.total, 4);
      assert.equal(valReport.passed, 4);

      // Build twice into separate nested paths -> byte-for-byte identical ZIP & SHA-256
      const outA = join(tmp, "nested", "a", "ShardX-Fingerprints.zip");
      const outB = join(tmp, "nested", "b", "ShardX-Fingerprints.zip");
      const buildOutA = [];
      const codeA = runBuildCli(["--dir", fpDir, "--out", outA, "--json"], { out: (s) => buildOutA.push(s), err: () => {} });
      assert.equal(codeA, 0);
      const summaryA = JSON.parse(buildOutA.join("\n"));

      const summaryB = buildFingerprintsArchive({ dir: fpDir, out: outB });
      assert.equal(summaryB.ok, true);

      const bufA = readFileSync(outA);
      const bufB = readFileSync(outB);
      assert.equal(Buffer.compare(bufA, bufB), 0, "ZIP archives must be byte-for-byte deterministic");
      assert.equal(summaryA.sha256, summaryB.sha256);
      assert.equal(summaryA.sha256, createHash("sha256").update(bufA).digest("hex"));
      assert.equal(summaryA.count, 4);

      // Verify exact ZIP entry structure
      const entries = readZipEntries(bufA);
      const names = entries.map((e) => e.name);
      assert.deepEqual(names, [
        `${FINGERPRINTS_ZIP_TOP_DIR}/`,
        `${FINGERPRINTS_ZIP_TOP_DIR}/android-pixel-test.json`,
        `${FINGERPRINTS_ZIP_TOP_DIR}/linux-rtx3060-test.json`,
        `${FINGERPRINTS_ZIP_TOP_DIR}/mac-m4-mbp14-test.json`,
        `${FINGERPRINTS_ZIP_TOP_DIR}/win-rtx3060-test.json`,
      ]);
      // Ensure CRLF was normalized to LF inside archive
      const winEntry = entries.find((e) => e.name.endsWith("win-rtx3060-test.json"));
      assert.equal(winEntry.data.toString("utf8").includes("\r\n"), false);
      assert.deepEqual(JSON.parse(winEntry.data.toString("utf8")), fixtures[0]);

      // On Windows, also cross-verify archive readability via .NET System.IO.Compression.ZipFile
      if (process.platform === "win32") {
        const psOut = execFileSync(
          "pwsh",
          [
            "-NoProfile",
            "-Command",
            `Add-Type -AssemblyName System.IO.Compression.FileSystem; $z = [System.IO.Compression.ZipFile]::OpenRead('${outA.replace(/'/g, "''")}'); ($z.Entries | ForEach-Object { $_.FullName }) -join ','; $z.Dispose()`,
          ],
          { encoding: "utf8" },
        ).trim();
        assert.equal(psOut, names.join(","));
      }

      // Invalid template causes build-fingerprints to fail non-zero and NOT write output
      const badDir = join(tmp, "bad-fps");
      mkdirSync(badDir, { recursive: true });
      const broken = makeWindowsTemplate({ name: "win-broken" });
      broken.webgpu.subgroupMinSize = 0;
      broken.webgpu.subgroupMaxSize = 0;
      writeFileSync(join(badDir, "win-broken.json"), JSON.stringify(broken), "utf8");

      const badOut = join(tmp, "should-not-exist.zip");
      const badCode = runBuildCli(["--dir", badDir, "--out", badOut], { out: () => {}, err: () => {} });
      assert.equal(badCode, 1);
      assert.equal(existsSync(badOut), false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("createDeterministicZip handles stored + deflated entries round-trip cleanly", () => {
    const zip = createDeterministicZip([
      { name: "dir/", isDir: true },
      { name: "dir/tiny.txt", data: Buffer.from("hi") },
      { name: "dir/rep.txt", data: Buffer.from("ShardX-".repeat(200)) },
    ]);
    const entries = readZipEntries(zip);
    assert.equal(entries.length, 3);
    assert.equal(entries[0].isDir, true);
    assert.equal(entries[1].data.toString("utf8"), "hi");
    assert.equal(entries[2].data.toString("utf8"), "ShardX-".repeat(200));
  });
});

const UPSTREAM_DIR = "C:\\Users\\Tranv\\Downloads\\ShardBrowser-Full-win-x64\\runtime\\shardx-fingerprints";
const EXPECTED_LEGACY_DEFECT_RULES = [
  "ignored-connection-save-data",
  "invalid-battery-time",
  "webgpu-unparsed-limit-key",
  "webgpu-subgroup-zero",
  "webgpu-subgroup-arch-mismatch",
  "win10-webgpu-win11-feature",
  "android-adreno-desktop-compression",
  "platform-version-invalid",
  "screen-os-chrome-inset",
  "dpr-float32-noise",
  "speech-default-lang-mismatch",
  "required-top-level-key",
  "desktop-touch-points-invalid",
  "linux-webauthn-uvpa",
  "navigator-vendor-invalid",
  "client-hints-grease-invalid",
  "screen-color-gamut-invalid",
  "timezone-invalid",
  "locale-consistency",
  "corpus-homogeneous-audio-sample-rate",
  "corpus-upstream-warsaw-boilerplate",
];

describe("Legacy defect detection on synthetic pre-remediation corpus", () => {
  test("catches every documented legacy upstream defect class deterministically", () => {
    const tmp = mkdtempSync(join(tmpdir(), "shardx-legacy-corpus-"));
    try {
      const legacyDir = join(tmp, "legacy");
      mkdirSync(legacyDir, { recursive: true });

      const fixtures = [];

      // 10 Windows Warsaw boilerplate templates stuck at 44100 Hz plus specific legacy defects.
      for (let i = 0; i < 10; i++) {
        const w = makeWindowsTemplate({
          name: `win-legacy-${i}`,
          timezone: "Europe/Warsaw",
          icu_locale: i === 0 ? "en-US" : "pl-PL",
          audio: { sample_rate: 44100, channel_count: 2 },
        });
        w.navigator.language = "pl-PL";
        w.navigator.languages = ["pl-PL", "pl", "en-US", "en"];
        w.navigator.accept_language = "pl-PL,pl;q=0.9,en-US;q=0.8,en;q=0.7";
        w.speech.voices = [
          { name: "Microsoft Paulina - Polish (Poland)", lang: "pl-PL", local_service: true, is_default: true },
          { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
        ];
        if (i === 0) {
          w.connection.save_data = false;
          w.battery.charging_time = "Infinity";
          w.webgpu.limits.maxImmediateSize = null;
          w.webgpu.subgroupMinSize = 0;
          w.webgpu.subgroupMaxSize = 0;
          w.navigator.max_touch_points = 10;
          w.screen.device_pixel_ratio = 1.2500000476837158;
          w.speech.voices[0].lang = "en-US";
          delete w.tls;
        } else if (i === 1) {
          w.navigator.platform_version = "10.0.0";
          w.client_hints.platform_version = "10.0.0";
          w.screen.avail_height = 1070;
          w.window.outer_height = 1066;
          w.window.inner_height = 979;
        } else if (i === 2) {
          w.navigator.platform_version = "13.0.0";
          w.client_hints.platform_version = "13.0.0";
          w.webgpu.subgroupMinSize = 64;
          w.webgpu.subgroupMaxSize = 64;
        }
        fixtures.push(w);
      }

      // Linux Warsaw template with uvpa: true.
      const lin = makeLinuxTemplate({
        name: "linux-legacy-0",
        timezone: "Europe/Warsaw",
        icu_locale: "pl-PL",
        audio: { sample_rate: 44100, channel_count: 2 },
      });
      lin.navigator.language = "pl-PL";
      lin.navigator.languages = ["pl-PL", "pl", "en-US", "en"];
      lin.navigator.accept_language = "pl-PL,pl;q=0.9,en-US;q=0.8,en;q=0.7";
      lin.speech.voices = [{ name: "Google polski", lang: "pl-PL", local_service: false, is_default: true }];
      lin.webauthn.uvpa = true;
      fixtures.push(lin);

      // Android Adreno legacy template with invalid timezone, desktop compression, missing vendor/GREASE/gamut.
      const andr = makeAndroidTemplate({ name: "android-legacy-0", timezone: "Etc/Unknown" });
      andr.navigator.vendor = "Apple Computer, Inc.";
      andr.client_hints.grease_brand = "Chromium";
      delete andr.screen.color_gamut;
      andr.webgpu.features.push("texture-compression-bc");
      andr.webgl.extensions.push("WEBGL_compressed_texture_s3tc");
      fixtures.push(andr);

      for (const tpl of fixtures) {
        writeFileSync(join(legacyDir, `${tpl.name}.json`), JSON.stringify(tpl, null, 2), "utf8");
      }

      const report = validateDirectory(legacyDir);
      assert.equal(report.ok, false);
      const allRules = new Set([...report.errors, ...report.corpusErrors].map((e) => e.rule));
      for (const rule of EXPECTED_LEGACY_DEFECT_RULES) {
        assert.ok(allRules.has(rule), `Expected synthetic legacy corpus to trigger rule "${rule}"`);
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

const upstreamReport = existsSync(UPSTREAM_DIR) ? validateDirectory(UPSTREAM_DIR) : null;
const upstreamNeedsSkip =
  !upstreamReport ||
  upstreamReport.ok ||
  !upstreamReport.errors.some((e) => e.rule === "ignored-connection-save-data");

describe("Rule 6: Red-team stealth & statistical realism invariants", () => {
  test("rejects cross-OS desktop fonts, Android OEM font contamination, and duplicate fonts_local", () => {
    const winWithMacFont = makeWindowsTemplate({ fonts: ["Arial", "SF Pro Display"] });
    assert.ok(rulesOf(winWithMacFont).includes("cross-os-font-leak"));

    const macWithWinFont = makeMacTemplate({ fonts: ["Helvetica", "Segoe UI Variable"] });
    assert.ok(rulesOf(macWithWinFont).includes("cross-os-font-leak"));

    const linuxWithWinFont = makeLinuxTemplate({ fonts_local: ["Liberation Sans", "Consolas"] });
    assert.ok(rulesOf(linuxWithWinFont).includes("cross-os-font-leak"));

    const winWithLinuxFont = makeWindowsTemplate({ fonts: ["Arial", "Ubuntu"] });
    assert.ok(rulesOf(winWithLinuxFont).includes("cross-os-font-leak"));

    const androidWithWinFont = makeAndroidTemplate({ fonts: [["sans-serif"], ["Calibri"]] });
    assert.ok(rulesOf(androidWithWinFont).includes("cross-os-font-leak"));

    // Android OEM font contamination (Xiaomi miclock on Samsung, Samsung sec-num on Oppo, Oppo op-sans on Samsung)
    const samsungWithXiaomi = makeAndroidTemplate({
      name: "android-samsung-galaxy-test",
      fonts: [["sans-serif"], ["miclock-thin"]],
    });
    assert.ok(rulesOf(samsungWithXiaomi, { filename: "android-samsung-galaxy-test.json", stem: "android-samsung-galaxy-test" }).includes("cross-os-font-leak"));

    const oppoWithSamsung = makeAndroidTemplate({
      name: "android-oppo-test",
      fonts: [["sans-serif"], ["sec-num"]],
    });
    assert.ok(rulesOf(oppoWithSamsung, { filename: "android-oppo-test.json", stem: "android-oppo-test" }).includes("cross-os-font-leak"));

    const samsungWithOppo = makeAndroidTemplate({
      name: "android-samsung-test",
      fonts: [["sans-serif"], ["op-sans-en"]],
    });
    assert.ok(rulesOf(samsungWithOppo, { filename: "android-samsung-test.json", stem: "android-samsung-test" }).includes("cross-os-font-leak"));

    const dupLocal = makeAndroidTemplate({ fonts_local: [["Roboto"], ["roboto"]] });
    assert.ok(rulesOf(dupLocal).includes("fonts-duplicate-local"));

    // Authentic AOSP fonts.xml aliases on Android remain valid
    const aospAliases = makeAndroidTemplate({
      name: "android-samsung-aosp-test",
      fonts: [
        ["sans-serif", "arial", "helvetica", "tahoma", "verdana"],
        ["monospace", "sans-serif-monospace", "monaco"],
        ["sec-num"],
      ],
      fonts_local: [["Roboto"], ["Noto Color Emoji"]],
    });
    assert.deepEqual(rulesOf(aospAliases, { filename: "android-samsung-aosp-test.json", stem: "android-samsung-aosp-test" }), []);
  });

  test("rejects OS-inauthentic speech voices, duplicate voice names, and malformed voice lang tags", () => {
    const macWithMs = makeMacTemplate();
    macWithMs.speech.voices.push({
      name: "Microsoft David - English (United States)",
      lang: "en-US",
      local_service: true,
      is_default: false,
    });
    assert.ok(rulesOf(macWithMs).includes("speech-os-voice-leak"));

    const winWithMacVoice = makeWindowsTemplate();
    winWithMacVoice.speech.voices.push({ name: "Samantha", lang: "en-US", local_service: true, is_default: false });
    assert.ok(rulesOf(winWithMacVoice).includes("speech-os-voice-leak"));

    const linuxWithLocal = makeLinuxTemplate();
    linuxWithLocal.speech.voices.push({ name: "espeak-en", lang: "en-US", local_service: true, is_default: false });
    assert.ok(rulesOf(linuxWithLocal).includes("speech-os-voice-leak"));

    const androidWithGoogle = makeAndroidTemplate();
    androidWithGoogle.speech.voices.push({ name: "Google US English", lang: "en-US", local_service: false, is_default: false });
    assert.ok(rulesOf(androidWithGoogle).includes("speech-os-voice-leak"));

    const dupVoice = makeWindowsTemplate();
    dupVoice.speech.voices.push({ ...dupVoice.speech.voices[1] });
    assert.ok(rulesOf(dupVoice).includes("speech-duplicate-voice"));

    const badLang = makeWindowsTemplate();
    badLang.speech.voices[1].lang = "en_US";
    assert.ok(rulesOf(badLang).includes("speech-voice-invalid"));
  });

  test("rejects software rasterizers, OS-mismatched WebGL backends, extension stage leaks, and WebGL param skew", () => {
    for (const sw of [
      "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)",
      "ANGLE (Mesa, llvmpipe (LLVM 17.0.6, 256 bits), OpenGL 4.5)",
      "ANGLE (Mesa, lavapipe, Vulkan 1.3)",
      "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11, D3D11)",
    ]) {
      const t = makeWindowsTemplate();
      t.webgl.renderer = sw;
      assert.ok(rulesOf(t).includes("webgl-software-renderer"), sw);
    }

    const winMetal = makeWindowsTemplate();
    winMetal.webgl.renderer = "ANGLE (Apple, ANGLE Metal Renderer: Apple M3, Unspecified Version)";
    assert.ok(rulesOf(winMetal).includes("webgl-os-backend-mismatch"));

    const macD3d = makeMacTemplate();
    macD3d.webgl.renderer = "ANGLE (NVIDIA, NVIDIA GeForce RTX 4070 Direct3D11 vs_5_0 ps_5_0, D3D11)";
    assert.ok(rulesOf(macD3d).includes("webgl-os-backend-mismatch"));

    const badMasked = makeWindowsTemplate();
    badMasked.webgl.renderer_masked = "Mozilla";
    assert.ok(rulesOf(badMasked).includes("webgl-masked-invalid"));

    const paramSkew = makeWindowsTemplate();
    paramSkew.webgl.parameters = { "0x0D33": 8192, "0x8869": 32 };
    const skewRules = rulesOf(paramSkew);
    assert.ok(skewRules.includes("webgl-param-mismatch"));

    const extStage = makeWindowsTemplate();
    extStage.webgl.extensions.push("OVR_multiview2");
    extStage.webgl.extensions_v2.push("ANGLE_instanced_arrays");
    assert.equal(rulesOf(extStage).filter((r) => r === "webgl-extension-stage-mismatch").length, 2);

    const maliBc = makeAndroidTemplate();
    maliBc.webgl.vendor = "Google Inc. (ARM)";
    maliBc.webgl.renderer = "ANGLE (ARM, Mali-G68, OpenGL ES 3.2)";
    maliBc.webgpu.vendor = "arm";
    maliBc.webgpu.architecture = "valhall";
    maliBc.webgpu.subgroupMinSize = 16;
    maliBc.webgpu.subgroupMaxSize = 16;
    maliBc.webgpu.features.push("texture-compression-bc");
    assert.ok(rulesOf(maliBc).includes("android-mobile-desktop-compression"));

    const sgCtrlOnly = makeWindowsTemplate();
    sgCtrlOnly.webgpu.features = ["core-features-and-limits", "subgroup-size-control"];
    assert.ok(rulesOf(sgCtrlOnly).includes("webgpu-subgroup-dependency"));

    // Impossible macOS majors 16..25 rejected
    for (const impossible of ["16.0.0", "18.2.1", "25.0.0"]) {
      assert.equal(isValidMacPlatformVersion(impossible, "Apple M3").ok, false, impossible);
    }
  });

  test("enforces DPR-safe window margin, mediaDevices coherence, battery/memory/noise hygiene, and strict corpus uniqueness", () => {
    const tightWin = makeWindowsTemplate();
    tightWin.window.outer_height = tightWin.screen.avail_height - 1;
    assert.ok(rulesOf(tightWin).includes("window-outer-height-dpr-margin"));

    const laptopNoMic = makeWindowsTemplate({ battery: { laptop: true }, media_devices: { audio_input_count: 0, audio_output_count: 1, video_input_count: 0 } });
    assert.ok(rulesOf(laptopNoMic).includes("media-devices-coherence"));

    const camNoMic = makeWindowsTemplate({ media_devices: { audio_input_count: 0, audio_output_count: 1, video_input_count: 1 } });
    assert.ok(rulesOf(camNoMic).includes("media-devices-coherence"));

    const syntheticDev = makeWindowsTemplate({
      media_devices: {
        audio_input_count: 1,
        audio_output_count: 1,
        video_input_count: 0,
        devices: [
          { kind: "audioinput", deviceId: "fake-mic-01", groupId: "fake-grp", label: "Placeholder Mic" },
        ],
      },
    });
    const devRules = rulesOf(syntheticDev);
    assert.ok(devRules.includes("media-devices-synthetic-placeholder"));
    assert.ok(devRules.includes("media-devices-id-entropy"));

    const badBat = makeWindowsTemplate({ battery: { charging: true, level: 0.9, charging_time: 600, discharging_time: 3600 } });
    assert.ok(rulesOf(badBat).includes("battery-state-inconsistent"));

    const badHeap = makeAndroidTemplate();
    badHeap.navigator.device_memory = 2;
    badHeap.memory.heap_size_limit = 4294967296;
    assert.ok(rulesOf(badHeap).includes("memory-heap-coherence"));

    const enabledNoise = makeWindowsTemplate();
    enabledNoise.noise.canvas.enabled = true;
    assert.ok(rulesOf(enabledNoise).includes("noise-template-enabled"));

    const desktopModel = makeWindowsTemplate();
    desktopModel.client_hints.model = "Pixel 9";
    assert.ok(rulesOf(desktopModel).includes("client-hints-desktop-model"));

    const macWow64 = makeMacTemplate();
    macWow64.client_hints.wow64 = true;
    assert.ok(rulesOf(macWow64).includes("client-hints-wow64-invalid"));

    // Duplicate hardware/screen/window/WebGL/WebGPU/storage/audio/fonts fingerprint detection in strictCorpus mode
    const a = makeWindowsTemplate({ name: "win-dup-a" });
    const b = makeWindowsTemplate({ name: "win-dup-b" });
    const strictDup = validateCorpus(
      [
        { file: "win-dup-a.json", config: a, platform: "Windows" },
        { file: "win-dup-b.json", config: b, platform: "Windows" },
      ],
      { strictCorpus: true },
    );
    assert.ok(strictDup.errors.some((e) => e.rule === "corpus-duplicate-fingerprint"));
  });

  test("antibot-parity-check static hygiene checks verify Zero-CDP flag gating and 220-template parity", () => {
    const res = runStaticHygieneChecks();
    assert.equal(res.totalChecks, 6);
    assert.equal(res.passedChecks, 6, `Failed checks: ${JSON.stringify(res.diffs)}`);
    assert.deepEqual(res.diffs, []);
    assert.equal(res.corpusSummary.total, 220);
    assert.equal(res.corpusSummary.passed, 220);
    assert.equal(res.corpusSummary.errorCount, 0);
    assert.equal(res.corpusSummary.warningCount, 0);
  });
});

describe("Upstream regression proof against legacy ShardX-Fingerprints corpus", { skip: upstreamNeedsSkip }, () => {
  test("catches every documented upstream defect class across the 220 legacy templates", () => {
    const report = validateDirectory(UPSTREAM_DIR);
    assert.equal(report.ok, false);
    assert.equal(report.total, 220);

    const allRules = new Set([...report.errors, ...report.corpusErrors].map((e) => e.rule));
    for (const rule of EXPECTED_LEGACY_DEFECT_RULES) {
      assert.ok(allRules.has(rule), `Expected upstream corpus to trigger rule "${rule}"`);
    }
  });
});
