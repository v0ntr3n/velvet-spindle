// Comprehensive unit tests for sanitizeFingerprintConfig(), engineConfig()
// sanitization parity, Win10/Win11 taskbar & window geometry clamping, and
// full 60-entry Android TTS voice catalog parity in the Node SDK.
import { test } from "node:test";
import assert from "node:assert/strict";

import {
  ANDROID_TTS_VOICES,
  DESKTOP_OUTER_HEIGHT_MARGIN,
  alignSpeechDefaultVoice,
  applyScreenStrategyWithHost,
  engineConfig,
  sanitizeFingerprintConfig,
} from "../dist/index.js";

test("sanitizeFingerprintConfig strips 0/0 WebGPU subgroups and fixes RDNA-2 (64,64) -> (32,64)", () => {
  const hd5300 = {
    navigator: { platform: "Windows", platform_version: "10.0.0" },
    client_hints: { platform_version: "10.0.0" },
    webgpu: {
      vendor: "intel",
      architecture: "gen-8",
      subgroupMinSize: 0,
      subgroupMaxSize: 0,
      features: ["depth-clip-control", "subgroups", "subgroup-size-control", "shader-f16"],
      limits: { maxTextureDimension2D: 16384, maxImmediateSize: null, maxInterStageShaderComponents: null },
    },
  };
  assert.equal(sanitizeFingerprintConfig(hd5300), true);
  assert.equal("subgroupMinSize" in hd5300.webgpu, false);
  assert.equal("subgroupMaxSize" in hd5300.webgpu, false);
  assert.deepEqual(hd5300.webgpu.features, ["depth-clip-control", "shader-f16"]);
  assert.deepEqual(hd5300.webgpu.limits, { maxTextureDimension2D: 16384 });
  assert.equal(sanitizeFingerprintConfig(hd5300), false, "idempotent");

  // RDNA-2 (64,64) -> (32,64)
  const rdna2 = {
    navigator: { platform: "Windows", platform_version: "19.0.0" },
    webgpu: {
      vendor: "amd",
      architecture: "rdna-2",
      subgroupMinSize: 64,
      subgroupMaxSize: 64,
      features: ["subgroups"],
    },
  };
  assert.equal(sanitizeFingerprintConfig(rdna2), true);
  assert.equal(rdna2.webgpu.subgroupMinSize, 32);
  assert.equal(rdna2.webgpu.subgroupMaxSize, 64);
  assert.equal(sanitizeFingerprintConfig(rdna2), false, "idempotent");

  // Non-RDNA-2 (GCN 64,64 and NVIDIA 32,32) stay untouched.
  const gcn = {
    navigator: { platform: "Windows", platform_version: "19.0.0" },
    webgpu: { vendor: "amd", architecture: "gcn-5", subgroupMinSize: 64, subgroupMaxSize: 64, features: ["subgroups"] },
  };
  assert.equal(sanitizeFingerprintConfig(gcn), false);
  assert.equal(gcn.webgpu.subgroupMinSize, 64);
});

test("sanitizeFingerprintConfig strips desktop BC/S3TC/BPTC/RGTC on mobile Adreno phone & tablet", () => {
  for (const isTablet of [false, true]) {
    const adreno = {
      navigator: {
        platform: "Android",
        user_agent: isTablet
          ? "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36"
          : "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36",
        vendor: "Google Inc.",
        language: "en-US",
        languages: ["en-US", "en"],
        accept_language: "en-US,en;q=0.9",
      },
      icu_locale: "en-US",
      client_hints: {
        mobile: !isTablet,
        grease_brand: "Not/A)Brand",
        grease_version: "8",
        grease_full_version: "8.0.0.0",
      },
      webgl: {
        vendor: "Google Inc. (Qualcomm)",
        renderer: "ANGLE (Qualcomm, Adreno (TM) 750, OpenGL ES 3.2)",
        extensions: [
          "WEBGL_compressed_texture_astc",
          "WEBGL_compressed_texture_etc",
          "WEBGL_compressed_texture_etc1",
          "WEBGL_compressed_texture_s3tc",
          "WEBGL_compressed_texture_s3tc_srgb",
          "EXT_texture_compression_bptc",
          "EXT_texture_compression_rgtc",
        ],
        extensions_v2: [
          "WEBGL_compressed_texture_astc",
          "WEBGL_compressed_texture_s3tc",
          "WEBGL_compressed_texture_s3tc_srgb",
          "EXT_texture_compression_bptc",
          "EXT_texture_compression_rgtc",
        ],
      },
      webgpu: {
        vendor: "qualcomm",
        architecture: "adreno-7xx",
        features: [
          "texture-compression-astc",
          "texture-compression-astc-sliced-3d",
          "texture-compression-etc2",
          "texture-compression-bc",
          "texture-compression-bc-sliced-3d",
        ],
      },
    };
    assert.equal(sanitizeFingerprintConfig(adreno), true);
    assert.deepEqual(adreno.webgpu.features, [
      "texture-compression-astc",
      "texture-compression-astc-sliced-3d",
      "texture-compression-etc2",
    ]);
    assert.deepEqual(adreno.webgl.extensions, [
      "WEBGL_compressed_texture_astc",
      "WEBGL_compressed_texture_etc",
      "WEBGL_compressed_texture_etc1",
    ]);
    assert.deepEqual(adreno.webgl.extensions_v2, ["WEBGL_compressed_texture_astc"]);
    assert.equal(sanitizeFingerprintConfig(adreno), false, "idempotent");
  }

  // Desktop Windows GPU keeps BC / S3TC / BPTC / RGTC intact.
  const desktop = {
    navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
    webgl: {
      vendor: "Google Inc. (NVIDIA)",
      renderer: "ANGLE (NVIDIA, RTX 4060)",
      extensions: ["WEBGL_compressed_texture_s3tc", "EXT_texture_compression_bptc", "EXT_texture_compression_rgtc"],
    },
    webgpu: { vendor: "nvidia", features: ["texture-compression-bc", "texture-compression-bc-sliced-3d"] },
  };
  assert.equal(sanitizeFingerprintConfig(desktop), false);
  assert.equal(desktop.webgpu.features.length, 2);
  assert.equal(desktop.webgl.extensions.length, 3);
});

test("sanitizeFingerprintConfig backfills Android metadata, rounds float32 DPR, cleans battery & connection", () => {
  const android = {
    navigator: {
      platform: "Android",
      user_agent: "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
      language: "vi-VN",
      max_touch_points: 5,
    },
    client_hints: { mobile: true, platform_version: "15.0.0" },
    screen: { width: 424, height: 942, avail_width: 424, avail_height: 942, device_pixel_ratio: 2.549999952316284 },
    window: { outer_width: 424, outer_height: 942, inner_width: 424, inner_height: 850 },
    battery: { charging: true, level: 1, charging_time: "Infinity", discharging_time: "Infinity" },
    connection: { effective_type: "4g", rtt_msec: 100, save_data: false },
  };
  assert.equal(sanitizeFingerprintConfig(android), true);
  assert.equal(android.navigator.vendor, "Google Inc.");
  assert.equal(android.client_hints.grease_brand, "Not/A)Brand");
  assert.equal(android.client_hints.grease_version, "8");
  assert.equal(android.client_hints.grease_full_version, "8.0.0.0");
  assert.equal(android.screen.color_gamut, "srgb");
  assert.equal(android.screen.device_pixel_ratio, 2.55);
  assert.deepEqual(android.navigator.languages, ["vi-VN", "vi", "fr-FR", "fr", "en-US", "en"]);
  assert.equal(android.navigator.accept_language, "vi-VN,vi;q=0.9,fr-FR;q=0.8,fr;q=0.7,en-US;q=0.6,en;q=0.5");
  assert.equal(android.icu_locale, "vi-VN");
  assert.equal(android.battery.charging_time, null);
  assert.equal(android.battery.discharging_time, null);
  assert.equal("save_data" in android.connection, false);
  assert.equal(android.navigator.max_touch_points, 5, "mobile touch points preserved");
  assert.equal(android.screen.avail_height, 942, "mobile avail_height not given desktop taskbar");
  assert.equal(android.speech.voices.length, 60);
  assert.equal(android.speech.voices[0].lang, "vi-VN");
  assert.equal(android.speech.voices[0].is_default, true);
  assert.equal(sanitizeFingerprintConfig(android), false, "idempotent");

  // Exact non-noisy DPRs (1.0625, 2.625) stay exact.
  const exactDpr = { screen: { width: 1808, height: 1017, avail_width: 1808, avail_height: 985, device_pixel_ratio: 1.0625 } };
  assert.equal(sanitizeFingerprintConfig(exactDpr), false);
  assert.equal(exactDpr.screen.device_pixel_ratio, 1.0625);

  // Android raw template with language="auto" preserves "auto" sentinel while backfilling concrete defaults & 60 voices.
  const rawAuto = {
    navigator: { platform: "Android", user_agent: "Mozilla/5.0 (Linux; Android 10; K) Mobile", language: "auto" },
    client_hints: { mobile: true },
  };
  assert.equal(sanitizeFingerprintConfig(rawAuto), true);
  assert.equal(rawAuto.navigator.language, "auto");
  assert.deepEqual(rawAuto.navigator.languages, ["en-US", "en"]);
  assert.equal(rawAuto.navigator.accept_language, "en-US,en;q=0.9");
  assert.equal(rawAuto.icu_locale, "en-US");
  assert.equal(rawAuto.speech.voices.length, 60);
  assert.equal(rawAuto.speech.voices[0].lang, "en-US");
  assert.equal(rawAuto.speech.voices[0].is_default, true);
});

test("sanitizeFingerprintConfig clamps non-laptop desktop touch and Linux webauthn.uvpa", () => {
  // Explicit battery.laptop === false
  const nonLaptopExplicit = {
    navigator: { platform: "Windows", max_touch_points: 10 },
    battery: { laptop: false },
  };
  assert.equal(sanitizeFingerprintConfig(nonLaptopExplicit), true);
  assert.equal(nonLaptopExplicit.navigator.max_touch_points, 0);

  // Real desktop template AC battery shape (win-rtx5090)
  const rtx5090 = {
    navigator: { platform: "Windows", max_touch_points: 10 },
    battery: { charging: true, level: 1, charging_time: 0, discharging_time: "Infinity" },
  };
  assert.equal(sanitizeFingerprintConfig(rtx5090), true);
  assert.equal(rtx5090.navigator.max_touch_points, 0);
  assert.equal(rtx5090.battery.discharging_time, null);

  // Windows laptop keeps touch points
  const laptop = {
    navigator: { platform: "Windows", max_touch_points: 10 },
    battery: { laptop: true },
  };
  assert.equal(sanitizeFingerprintConfig(laptop), false);
  assert.equal(laptop.navigator.max_touch_points, 10);

  // Linux desktop enforces webauthn.uvpa = false
  const linux = {
    navigator: { platform: "Linux x86_64", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    webauthn: { uvpa: true },
  };
  assert.equal(sanitizeFingerprintConfig(linux), true);
  assert.equal(linux.webauthn.uvpa, false);
  assert.equal(sanitizeFingerprintConfig(linux), false);
});

test("sanitizeFingerprintConfig enforces Win11 48px / Win10 40px / Mac Dock / Linux panel insets and outer_height <= avail_height", () => {
  // Win11 (win-rx6400 shape: pv=19.0.0 with 40px taskbar and outer_height=1039) -> 48px taskbar (1032) & clamped window!
  const win11 = {
    navigator: { platform: "Windows", platform_version: "19.0.0" },
    client_hints: { platform_version: "19.0.0" },
    screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1040, avail_top: 0 },
    window: { outer_width: 1920, outer_height: 1039, inner_width: 1920, inner_height: 952 },
  };
  assert.equal(sanitizeFingerprintConfig(win11), true);
  assert.equal(win11.screen.avail_height, 1032);
  assert.ok(win11.window.outer_height <= win11.screen.avail_height);
  assert.equal(win11.window.outer_height, 1032 - DESKTOP_OUTER_HEIGHT_MARGIN);
  assert.equal(win11.window.inner_height, win11.window.outer_height - 87);
  assert.equal(sanitizeFingerprintConfig(win11), false, "idempotent");

  // Win10 (pv=10.0.0) with 0px taskbar & oversized window -> 40px taskbar (1040) & clamped window!
  const win10 = {
    navigator: { platform: "Windows", platform_version: "10.0.0" },
    client_hints: { platform_version: "10.0.0" },
    screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1080 },
    window: { outer_width: 2000, outer_height: 1080, inner_width: 2000, inner_height: 993 },
  };
  assert.equal(sanitizeFingerprintConfig(win10), true);
  assert.equal(win10.screen.avail_height, 1040);
  assert.equal(win10.window.outer_width, 1920);
  assert.equal(win10.window.outer_height, 1040 - DESKTOP_OUTER_HEIGHT_MARGIN);
  assert.equal(win10.window.inner_width, 1920);
  assert.equal(win10.window.inner_height, win10.window.outer_height - 87);

  // use_host with Win11 platform_version defaults taskbar to 48px when avail_height absent.
  const win11Host = {
    navigator: { platform: "Windows", platform_version: "19.0.0" },
    client_hints: { platform_version: "19.0.0" },
    screen: { width: 1920, height: 1080 },
  };
  applyScreenStrategyWithHost(win11Host, "use_host", [1920, 1080], 1);
  assert.equal(win11Host.screen.avail_height, 1032);

  // macOS 0px Dock inset gets menu bar + Dock inset and clamped window.
  const mac = {
    navigator: { platform: "macOS", user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" },
    screen: { width: 1440, height: 900, avail_width: 1440, avail_height: 874, avail_top: 26 },
    window: { outer_width: 1440, outer_height: 873, inner_width: 1440, inner_height: 786 },
  };
  assert.equal(sanitizeFingerprintConfig(mac), true);
  assert.ok(mac.screen.avail_top >= 24);
  assert.ok(mac.screen.avail_top + mac.screen.avail_height < mac.screen.height);
  assert.ok(mac.window.outer_height <= mac.screen.avail_height);

  // Linux 0px taskbar (linux-rtx3060) gets panel inset; GNOME 27px top bar stays intact.
  const linuxZero = {
    navigator: { platform: "Linux", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    webauthn: { uvpa: false },
    screen: { width: 1808, height: 1017, avail_width: 1808, avail_height: 1017 },
    window: { outer_width: 1808, outer_height: 1016, inner_width: 1808, inner_height: 929 },
  };
  assert.equal(sanitizeFingerprintConfig(linuxZero), true);
  assert.equal(linuxZero.screen.avail_height, 985);
  assert.ok(linuxZero.window.outer_height <= linuxZero.screen.avail_height);

  // Windows 1.25x DPR mod-4 regression (#73): avail_height=816 (0 mod 4) with outer_height=815
  // (3 mod 4 -> +2 DIP -> 817 > 816) clamps to 814 (2 mod 4 -> +1 DIP -> 815 <= 816).
  const win125Dpr = {
    navigator: { platform: "Windows", platform_version: "19.0.0" },
    client_hints: { platform_version: "19.0.0" },
    screen: { width: 1536, height: 864, avail_width: 1536, avail_height: 816, device_pixel_ratio: 1.25 },
    window: { outer_width: 1536, outer_height: 815, inner_width: 1536, inner_height: 728 },
  };
  assert.equal(DESKTOP_OUTER_HEIGHT_MARGIN, 2);
  assert.equal(sanitizeFingerprintConfig(win125Dpr), true);
  assert.equal(win125Dpr.window.outer_height, 814);
  assert.equal(win125Dpr.window.inner_height, 727);
  assert.equal(sanitizeFingerprintConfig(win125Dpr), false, "idempotent");

  const linuxGnome = {
    navigator: { platform: "Linux", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    webauthn: { uvpa: false },
    screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1053, avail_top: 27 },
    window: { outer_width: 1920, outer_height: 1051, inner_width: 1920, inner_height: 964 },
  };
  assert.equal(sanitizeFingerprintConfig(linuxGnome), false);
});

test("ANDROID_TTS_VOICES has 60 entries and alignSpeechDefaultVoice seeds all 60 with legacy BCP-47 parity", () => {
  assert.equal(ANDROID_TTS_VOICES.length, 60);
  assert.deepEqual(ANDROID_TTS_VOICES[0], ["English United States", "en-US"]);
  assert.equal(new Set(ANDROID_TTS_VOICES.map(([, lang]) => lang)).size, 60);

  // Exact match (vi-VN) moves to index 0 with all 60 voices.
  const vi = {
    navigator: { language: "vi-VN", user_agent: "Mozilla/5.0 (Linux; Android 14; Pixel 8)" },
    client_hints: { mobile: true },
  };
  assert.equal(alignSpeechDefaultVoice(vi), true);
  assert.equal(vi.speech.voices.length, 60);
  assert.equal(vi.speech.voices[0].lang, "vi-VN");
  assert.equal(vi.speech.voices[0].name, "Vietnamese Vietnam");
  assert.equal(vi.speech.voices[0].is_default, true);
  assert.ok(vi.speech.voices.slice(1).every((v) => v.is_default === false && v.local_service === true));
  assert.equal(alignSpeechDefaultVoice(vi), false, "idempotent");

  // Legacy BCP-47 alias (iw-IL -> he-IL, in-ID -> id-ID, tl-PH -> fil-PH)
  for (const [input, expected] of [["iw-IL", "he-IL"], ["in-ID", "id-ID"], ["tl-PH", "fil-PH"]]) {
    const p = { navigator: { language: input, platform: "Android" } };
    assert.equal(alignSpeechDefaultVoice(p), true, input);
    assert.equal(p.speech.voices.length, 60);
    assert.equal(p.speech.voices[0].lang, expected, input);
    assert.equal(p.speech.voices[0].is_default, true);
  }

  // Primary language match (es-419 -> es-US) & unknown fallback (fo-FO -> en-US, never as_IN)
  const es419 = { navigator: { language: "es-419", platform: "Android" } };
  assert.equal(alignSpeechDefaultVoice(es419), true);
  assert.equal(es419.speech.voices[0].lang, "es-US");

  const unknown = { navigator: { language: "fo-FO", platform: "Android" } };
  assert.equal(alignSpeechDefaultVoice(unknown), true);
  assert.equal(unknown.speech.voices.length, 60);
  assert.equal(unknown.speech.voices[0].lang, "en-US");
  assert.equal(unknown.speech.voices[0].is_default, true);
});

test("engineConfig automatically runs sanitizeFingerprintConfig without mutating source config", () => {
  const src = {
    name: "dirty-profile",
    _meta: { gpu_preset_id: "win-hd5300" },
    ui_language: "host",
    navigator: { platform: "Windows", platform_version: "19.0.0", max_touch_points: 10 },
    client_hints: { platform_version: "19.0.0" },
    screen: { width: 1920, height: 1080, avail_width: 1920, avail_height: 1040, device_pixel_ratio: 2.549999952316284 },
    window: { outer_width: 1920, outer_height: 1039, inner_width: 1920, inner_height: 952 },
    battery: { laptop: false, discharging_time: "Infinity" },
    connection: { rtt_msec: 50, save_data: false },
    webgpu: {
      vendor: "intel",
      architecture: "gen-8",
      subgroupMinSize: 0,
      subgroupMaxSize: 0,
      features: ["subgroups", "subgroup-size-control", "depth-clip-control"],
      limits: { maxTextureDimension2D: 16384, maxImmediateSize: null },
    },
  };
  const out = engineConfig(src);
  assert.equal("_meta" in out, false);
  assert.equal("ui_language" in out, false);
  assert.equal(out.navigator.max_touch_points, 0);
  assert.equal(out.screen.avail_height, 1032);
  assert.equal(out.screen.device_pixel_ratio, 2.55);
  assert.ok(out.window.outer_height <= out.screen.avail_height);
  assert.equal(out.battery.discharging_time, null);
  assert.equal("save_data" in out.connection, false);
  assert.equal("subgroupMinSize" in out.webgpu, false);
  assert.deepEqual(out.webgpu.features, ["depth-clip-control"]);
  assert.deepEqual(out.webgpu.limits, { maxTextureDimension2D: 16384 });

  // Source object was NOT mutated.
  assert.equal(src._meta.gpu_preset_id, "win-hd5300");
  assert.equal(src.navigator.max_touch_points, 10);
  assert.equal(src.screen.avail_height, 1040);
  assert.equal(src.webgpu.subgroupMinSize, 0);
  assert.equal(src.connection.save_data, false);
});

test("alignSpeechDefaultVoice promotes locale-matched remote voice on cross-OS and preserves canonical order on same-OS (#81, #110)", () => {
  // Cross-OS (macOS profile on Windows host): Samantha [en-US] already at index 0 (local_service: true),
  // but Google Deutsch [de-DE] sits first in the local_service: false remote block.
  const macEn = {
    navigator: { platform: "macOS", language: "en-US" },
    speech: {
      voices: [
        { name: "Samantha", lang: "en-US", local_service: true, is_default: true },
        { name: "Anna", lang: "de-DE", local_service: true, is_default: false },
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
        { name: "Google français", lang: "fr-FR", local_service: false, is_default: false },
      ],
    },
  };
  assert.equal(alignSpeechDefaultVoice(macEn, "Windows"), true);
  assert.equal(macEn.speech.voices[0].name, "Samantha");
  assert.equal(macEn.speech.voices[0].is_default, true);
  assert.equal(macEn.speech.voices[2].name, "Google US English");
  assert.equal(macEn.speech.voices[2].local_service, false);
  assert.equal(macEn.speech.voices[2].is_default, false);
  assert.ok(macEn.speech.voices.slice(1).every((v) => v.is_default === false));
  assert.equal(alignSpeechDefaultVoice(macEn, "Windows"), false, "idempotent once cross-OS remote block aligned");

  // Unmatched remote locale (vi-VN) on cross-OS promotes en-US fallback to first remote slot.
  const macVi = {
    navigator: { platform: "macOS", language: "vi-VN" },
    speech: {
      voices: [
        { name: "Linh", lang: "vi-VN", local_service: true, is_default: true },
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
      ],
    },
  };
  assert.equal(alignSpeechDefaultVoice(macVi, "Windows"), true);
  assert.equal(macVi.speech.voices[0].name, "Linh");
  assert.equal(macVi.speech.voices[0].is_default, true);
  assert.equal(macVi.speech.voices[1].name, "Google US English");
  assert.equal(macVi.speech.voices[1].is_default, false);
  assert.equal(alignSpeechDefaultVoice(macVi, "Windows"), false, "idempotent");

  // Same-OS (Windows profile on Windows host) with voices[0].local_service === true:
  // restores canonical Chrome remote Google voice order (Google Deutsch first, Google US English second, ...).
  const winSameOs = {
    navigator: { platform: "Win32", language: "ja-JP" },
    speech: {
      voices: [
        { name: "Microsoft Ayumi - Japanese (Japan)", lang: "ja-JP", local_service: true, is_default: true },
        { name: "Microsoft Haruka - Japanese (Japan)", lang: "ja-JP", local_service: true, is_default: false },
        { name: "Google 日本語", lang: "ja-JP", local_service: false, is_default: false },
        { name: "Google\u00a0普通话（中国大陆）", lang: "zh-CN", local_service: false, is_default: false },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
        { name: "Google UK English Female", lang: "en-GB", local_service: false, is_default: false },
      ],
    },
  };
  assert.equal(alignSpeechDefaultVoice(winSameOs, "Windows"), true);
  assert.equal(winSameOs.speech.voices[0].name, "Microsoft Ayumi - Japanese (Japan)");
  assert.equal(winSameOs.speech.voices[0].is_default, true);
  assert.deepEqual(
    winSameOs.speech.voices.slice(2).map((v) => v.name),
    [
      "Google Deutsch",
      "Google US English",
      "Google UK English Female",
      "Google 日本語",
      "Google\u00a0普通话（中国大陆）",
    ],
  );
  assert.ok(winSameOs.speech.voices.slice(1).every((v) => v.is_default === false));
  assert.equal(alignSpeechDefaultVoice(winSameOs, "Windows"), false, "idempotent once canonical");

  // Same-OS (macOS on macOS) also restores canonical order instead of promoting Google US English ahead of Google Deutsch.
  assert.equal(alignSpeechDefaultVoice(macEn, "macOS"), true);
  assert.deepEqual(
    macEn.speech.voices.slice(2).map((v) => v.name),
    ["Google Deutsch", "Google US English", "Google français"],
  );
  assert.equal(alignSpeechDefaultVoice(macEn, "macOS"), false, "idempotent on same-OS macOS");

  // Same-OS desktop with local voices whose locales don't match navigator.language
  // (e.g. win-amd-00001638 ja-JP SAPI voices with en-US locale):
  // MUST keep a local_service: true voice strictly at index 0 AND canonically sort
  // remote Google voices at i > 0 (never promote Google US English to index 0).
  const winJaWithEnLocale = {
    navigator: { platform: "Win32", language: "en-US" },
    speech: {
      voices: [
        { name: "Microsoft Ayumi - Japanese (Japan)", lang: "ja-JP", local_service: true, is_default: true },
        { name: "Microsoft Haruka - Japanese (Japan)", lang: "ja-JP", local_service: true, is_default: false },
        { name: "Google 日本語", lang: "ja-JP", local_service: false, is_default: false },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      ],
    },
  };
  assert.equal(alignSpeechDefaultVoice(winJaWithEnLocale, "Windows"), true);
  assert.equal(winJaWithEnLocale.speech.voices[0].local_service, true);
  assert.equal(winJaWithEnLocale.speech.voices[0].name, "Microsoft Ayumi - Japanese (Japan)");
  assert.equal(winJaWithEnLocale.speech.voices[0].is_default, true);
  assert.deepEqual(
    winJaWithEnLocale.speech.voices.slice(2).map((v) => v.name),
    ["Google Deutsch", "Google US English", "Google 日本語"],
  );
  assert.ok(winJaWithEnLocale.speech.voices.slice(1).every((v) => v.is_default === false));
  assert.equal(alignSpeechDefaultVoice(winJaWithEnLocale, "Windows"), false, "idempotent");

  // Same-OS desktop where voices[0] was remote while a local voice exists later:
  // moves local voice to index 0 and sorts remaining remote voices canonically.
  const winLocalLater = {
    navigator: { platform: "Win32", language: "fr-FR" },
    speech: {
      voices: [
        { name: "Google français", lang: "fr-FR", local_service: false, is_default: true },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
        { name: "Microsoft Haruka - Japanese (Japan)", lang: "ja-JP", local_service: true, is_default: false },
      ],
    },
  };
  assert.equal(alignSpeechDefaultVoice(winLocalLater, "Windows"), true);
  assert.equal(winLocalLater.speech.voices[0].local_service, true);
  assert.equal(winLocalLater.speech.voices[0].name, "Microsoft Haruka - Japanese (Japan)");
  assert.deepEqual(
    winLocalLater.speech.voices.slice(1).map((v) => v.name),
    ["Google Deutsch", "Google US English", "Google français"],
  );
  assert.equal(alignSpeechDefaultVoice(winLocalLater, "Windows"), false, "idempotent");

  // Same-OS desktop with ONLY remote voices (has_local == false, e.g. Linux desktop):
  // promotes matched locale to index 0 AND unconditionally sorts remaining remotes (i > 0) canonically.
  const linuxRemoteOnly = {
    navigator: { platform: "Linux x86_64", language: "fr-FR" },
    speech: {
      voices: [
        { name: "Google 日本語", lang: "ja-JP", local_service: false, is_default: true },
        { name: "Google US English", lang: "en-US", local_service: false, is_default: false },
        { name: "Google français", lang: "fr-FR", local_service: false, is_default: false },
        { name: "Google Deutsch", lang: "de-DE", local_service: false, is_default: false },
      ],
    },
  };
  assert.equal(alignSpeechDefaultVoice(linuxRemoteOnly, "Linux"), true);
  assert.equal(linuxRemoteOnly.speech.voices[0].name, "Google français");
  assert.equal(linuxRemoteOnly.speech.voices[0].is_default, true);
  assert.deepEqual(
    linuxRemoteOnly.speech.voices.slice(1).map((v) => v.name),
    ["Google Deutsch", "Google US English", "Google 日本語"],
  );
  assert.equal(alignSpeechDefaultVoice(linuxRemoteOnly, "Linux"), false, "idempotent");
});
