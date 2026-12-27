// Shared ShardX 159.0.8154.58 fingerprint template schema & anti-bot invariants.
//
// Aligns strictly with `chrome.dll` (`profile_loader.cc`), `src-tauri/src/platform_version.rs`,
// `src-tauri/src/gpu_caps.rs`, `src-tauri/src/launch.rs`, and the curated template corpus
// under `fingerprints/`.

import { readdirSync, readFileSync, statSync } from "node:fs";
import { basename, extname, join } from "node:path";

export const FINGERPRINTS_ZIP_TOP_DIR = "shardx-fingerprints";

export const EXPECTED_CHROME_MAJOR = "159";
export const EXPECTED_CHROME_BUILD = 8154;

/**
 * Shipped Chromium full versions per platform (matches `runtime.json` and
 * `src-tauri/src/runtime.rs`). Windows & macOS ship `.59`; Linux & Android ship `.58`.
 */
export const EXPECTED_VERSIONS_BY_PLATFORM = Object.freeze({
  Windows: Object.freeze({ full: "159.0.8154.59", patch: 59 }),
  macOS: Object.freeze({ full: "159.0.8154.59", patch: 59 }),
  Linux: Object.freeze({ full: "159.0.8154.58", patch: 58 }),
  Android: Object.freeze({ full: "159.0.8154.58", patch: 58 }),
});

/** Deterministic Chromium 159 GREASE brand/version (`runtime.json`). */
export const EXPECTED_GREASE = Object.freeze({
  brand: "Not/A)Brand",
  version: "8",
  fullVersion: "8.0.0.0",
});

export const ALLOWED_PLATFORMS = Object.freeze(["Windows", "macOS", "Linux", "Android"]);

export const PLATFORM_PREFIX_MAP = Object.freeze({
  win: "Windows",
  mac: "macOS",
  linux: "Linux",
  android: "Android",
});

export const VALID_PLATFORM_VALUES = Object.freeze({
  Windows: new Set(["Win32"]),
  macOS: new Set(["MacIntel"]),
  Linux: new Set(["Linux x86_64", "Linux aarch64"]),
  // Chromium Android frozen `navigator.platform` is `"Linux armv81"` (digit 1);
  // also accept `"Linux armv8l"` / `"Linux aarch64"` if encountered.
  Android: new Set(["Linux armv81", "Linux armv8l", "Linux aarch64"]),
});

/** UniversalApiContract values Chrome reports on Windows (`platform_version.rs`). */
export const VALID_WINDOWS_PLATFORM_VERSIONS = new Set(["10.0.0", "15.0.0", "19.0.0"]);

/** WebGPU features absent from Windows 10 in-box D3D12 (no SM 6.6 / OPTIONS8). */
export const WINDOWS11_WEBGPU_FEATURES = new Set([
  "subgroup-size-control",
  "texture-compression-unaligned",
  "atomic-vec2u-min-max",
]);

/** Desktop-only texture compression formats invalid on Qualcomm Adreno mobile GPUs. */
export const DESKTOP_ADRENO_FORBIDDEN_WEBGPU_FEATURES = new Set([
  "texture-compression-bc",
  "texture-compression-bc-sliced-3d",
]);

export const DESKTOP_ADRENO_FORBIDDEN_WEBGL_EXTS = new Set([
  "WEBGL_compressed_texture_s3tc",
  "WEBGL_compressed_texture_s3tc_srgb",
  "EXT_texture_compression_bptc",
  "EXT_texture_compression_rgtc",
]);

/** Software / CPU rasterizers that must never appear in hardware fingerprint templates. */
export const SOFTWARE_RENDERER_RE =
  /\b(?:swiftshader|llvmpipe|lavapipe|softpipe|swrast|osmesa|software\s+rasterizer|microsoft\s+basic\s+render\s+driver|apple\s+software\s+renderer)\b/i;

/** WebGL1-only extensions that must not appear in `webgl.extensions_v2`. */
export const WEBGL1_ONLY_EXTENSIONS = new Set([
  "ANGLE_instanced_arrays",
  "EXT_blend_minmax",
  "EXT_frag_depth",
  "EXT_shader_texture_lod",
  "EXT_sRGB",
  "OES_element_index_uint",
  "OES_fbo_render_mipmap",
  "OES_standard_derivatives",
  "OES_texture_float",
  "OES_texture_half_float",
  "OES_texture_half_float_linear",
  "OES_vertex_array_object",
  "WEBGL_depth_texture",
  "WEBGL_draw_buffers",
  "WEBGL_color_buffer_float",
]);

/** WebGL2-only extensions that must not appear in `webgl.extensions`. */
export const WEBGL2_ONLY_EXTENSIONS = new Set([
  "EXT_disjoint_timer_query_webgl2",
  "OVR_multiview2",
  "EXT_color_buffer_float",
  "WEBGL_provoking_vertex",
  "WEBGL_clip_cull_distance",
  "EXT_conservative_depth",
  "EXT_render_snorm",
  "EXT_texture_norm16",
  "OES_draw_buffers_indexed",
  "OES_sample_variables",
  "OES_shader_multisample_interpolation",
]);

/** OS-exclusive desktop font families that must never leak onto a different OS. */
export const OS_EXCLUSIVE_FONT_PATTERNS = Object.freeze({
  Windows: [
    /^segoe\s+ui\b/i,
    /^segoe\s+fluent\b/i,
    /^segoe\s+mdl2\b/i,
    /^calibri$/i,
    /^cambria$/i,
    /^candara$/i,
    /^consolas$/i,
    /^constantia$/i,
    /^corbel$/i,
    /^cascadia\b/i,
    /^aptos\b/i,
    /^meiryo\b/i,
    /^yu\s+gothic\b/i,
    /^ms\s+(?:gothic|mincho|pgothic|pmincho)$/i,
    /^malgun\s+gothic$/i,
    /^microsoft\s+(?:yahei|jhenghei|sans\s+serif|himalaya|new\s+tai\s+lue|phagspa|tai\s+le|yi\s+baiti)$/i,
    /^nirmala\s+ui$/i,
    /^sitka\b/i,
    /^wingdings\b/i,
    /^webdings$/i,
  ],
  macOS: [
    /^sf\s+(?:pro|mono|compact)\b/i,
    /^apple\s+(?:color\s+emoji|sd\s+gothic\s+neo|chancery|braille|symbols)$/i,
    /^menlo$/i,
    /^avenir\b/i,
    /^pingfang\b/i,
    /^hiragino\b/i,
    /^lucida\s+grande$/i,
    /^helvetica\s+neue$/i,
    /^geneva$/i,
    /^optima$/i,
    /^chalkboard\b/i,
    /^marker\s+felt$/i,
    /^hoefler\s+text$/i,
    /^thonburi$/i,
  ],
  Linux: [
    /^ubuntu(?:\s|$|-)/i,
    /^dejavu\s+(?:sans|serif|sans\s+mono)$/i,
    /^liberation\s+(?:sans|serif|mono)$/i,
    /^cantarell$/i,
    /^bitstream\s+vera\b/i,
  ],
});

/** macOS-exclusive system speech voice names that must never appear on non-macOS OSes. */
export const MACOS_EXCLUSIVE_VOICE_NAMES = new Set([
  "Samantha",
  "Daniel",
  "Karen",
  "Moira",
  "Rishi",
  "Tessa",
  "Fred",
  "Alex",
  "Kyoko",
  "Thomas",
  "Anna",
  "Mónica",
  "Alice",
  "Xander",
  "Zosia",
  "Alva",
  "Yuna",
  "Fiona",
]);

/** Synthetic mediaDevices label/deviceId placeholder patterns that must never ship. */
export const SYNTHETIC_MEDIA_DEVICE_RE = /\b(?:fake|placeholder|dummy|mock|test[-_\s]?device|synthetic)\b/i;

/** Minimum DPR-safe margin (CSS px) below `screen.avail_height` for desktop `window.outer_height`. */
export const DESKTOP_WINDOW_OUTER_HEIGHT_MIN_MARGIN_PX = 2;

/** Exact 31 standard WebGPU limits parsed by ShardX `chrome.dll` (`profile_loader.cc`). */
export const STANDARD_WEBGPU_LIMIT_KEYS = Object.freeze([
  "maxTextureDimension1D",
  "maxTextureDimension2D",
  "maxTextureDimension3D",
  "maxTextureArrayLayers",
  "maxBindGroups",
  "maxBindGroupsPlusVertexBuffers",
  "maxBindingsPerBindGroup",
  "maxDynamicUniformBuffersPerPipelineLayout",
  "maxDynamicStorageBuffersPerPipelineLayout",
  "maxSampledTexturesPerShaderStage",
  "maxSamplersPerShaderStage",
  "maxStorageBuffersPerShaderStage",
  "maxStorageTexturesPerShaderStage",
  "maxUniformBuffersPerShaderStage",
  "maxUniformBufferBindingSize",
  "maxStorageBufferBindingSize",
  "minUniformBufferOffsetAlignment",
  "minStorageBufferOffsetAlignment",
  "maxVertexBuffers",
  "maxBufferSize",
  "maxVertexAttributes",
  "maxVertexBufferArrayStride",
  "maxInterStageShaderVariables",
  "maxColorAttachments",
  "maxColorAttachmentBytesPerSample",
  "maxComputeWorkgroupStorageSize",
  "maxComputeInvocationsPerWorkgroup",
  "maxComputeWorkgroupSizeX",
  "maxComputeWorkgroupSizeY",
  "maxComputeWorkgroupSizeZ",
  "maxComputeWorkgroupsPerDimension",
]);

/** 6 WebGPU limit keys ignored by `chrome.dll` (`profile_loader.cc`); must not be shipped. */
export const UNPARSED_WEBGPU_LIMIT_KEYS = new Set([
  "maxImmediateSize",
  "maxInterStageShaderComponents",
  "maxStorageBuffersInVertexStage",
  "maxStorageTexturesInVertexStage",
  "maxStorageBuffersInFragmentStage",
  "maxStorageTexturesInFragmentStage",
]);

/** All 25 WebGPU feature strings present in ShardX 159 `chrome.dll`. */
export const KNOWN_WEBGPU_FEATURES = new Set([
  "atomic-vec2u-min-max",
  "bgra8unorm-storage",
  "clip-distances",
  "core-features-and-limits",
  "depth-clip-control",
  "depth32float-stencil8",
  "dual-source-blending",
  "float32-blendable",
  "float32-filterable",
  "indirect-first-instance",
  "primitive-index",
  "rg11b10ufloat-renderable",
  "shader-f16",
  "subgroup-size-control",
  "subgroups",
  "texture-component-swizzle",
  "texture-compression-astc",
  "texture-compression-astc-sliced-3d",
  "texture-compression-bc",
  "texture-compression-bc-sliced-3d",
  "texture-compression-etc2",
  "texture-compression-unaligned",
  "texture-formats-tier1",
  "texture-formats-tier2",
  "timestamp-query",
]);

/** Top-level keys forbidden inside shared library templates (launcher/runtime only). */
export const FORBIDDEN_TEMPLATE_TOP_LEVEL_KEYS = new Set(["_meta", "proxy", "storage"]);

/** Top-level keys recognized by ShardX `chrome.dll` (`profile_loader.cc`) and valid in templates. */
export const ALLOWED_TEMPLATE_TOP_LEVEL_KEYS = new Set([
  "name",
  "notes",
  "navigator",
  "client_hints",
  "screen",
  "webgl",
  "webgpu",
  "audio",
  "speech",
  "fonts",
  "fonts_local",
  "icu_locale",
  "timezone",
  "geolocation",
  "connection",
  "motion",
  "noise",
  "chrome_validation",
  "storage_estimate",
  "webauthn",
  "network",
  "memory",
  "window",
  "battery",
  "media_devices",
  "ui_language",
  "allow_policy_extensions",
  "disabled_spoofing",
  "tls",
]);

/** Required top-level sections for every template in the curated fingerprint library. */
export const REQUIRED_TEMPLATE_TOP_LEVEL_KEYS = Object.freeze([
  "name",
  "timezone",
  "icu_locale",
  "navigator",
  "client_hints",
  "screen",
  "window",
  "webgl",
  "audio",
  "connection",
  "storage_estimate",
  "webauthn",
  "memory",
  "battery",
  "media_devices",
  "speech",
  "noise",
  "tls",
]);

/** Retired library template IDs (`src-tauri/src/runtime.rs` / `sdks/node/src/runtime.ts`). */
export const RETIRED_TEMPLATE_IDS = new Set(["linux-unknown-amdcedardr"]);

/** Chromium 159 quantized `navigator.deviceMemory` values (desktop cap raised to 16/32 in M159). */
export const VALID_DEVICE_MEMORY = new Set([0.25, 0.5, 1, 2, 4, 8, 16, 32]);

export const VALID_AUDIO_SAMPLE_RATES = new Set([44100, 48000, 88200, 96000, 192000]);

export const VALID_COLOR_GAMUTS = new Set(["srgb", "p3", "rec2020"]);

export const ANDROID_CHROME_INSET_RANGE = Object.freeze({ min: 56, max: 200 });
export const ANDROID_TABLET_MIN_SHORT_EDGE = 600;

/** Canonical order of Chrome's built-in remote Google TTS voices (`launch.rs`). */
export const CANONICAL_GOOGLE_REMOTE_VOICES = Object.freeze([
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
]);

const CANONICAL_REMOTE_RANK = new Map(CANONICAL_GOOGLE_REMOTE_VOICES.map((name, i) => [name, i]));

export function canonicalRemoteVoiceRank(voice) {
  if (!isPlainObject(voice) || typeof voice.name !== "string") return -1;
  const normalized = voice.name.replace(/\u00a0/g, " ");
  return CANONICAL_REMOTE_RANK.get(normalized) ?? -1;
}

export const DEFAULT_MIN_DESKTOP_CORPUS = 10;

const isPlainObject = (v) => typeof v === "object" && v !== null && !Array.isArray(v);
const isNonEmptyString = (v) => typeof v === "string" && v.trim().length > 0;
const isFiniteNumber = (v) => typeof v === "number" && Number.isFinite(v);
const isPositiveInt = (v) => Number.isInteger(v) && v > 0;
const isNonNegInt = (v) => Number.isInteger(v) && v >= 0;

export function isPowerOfTwo(n) {
  return Number.isInteger(n) && n > 0 && (n & (n - 1)) === 0;
}

/**
 * Checks that `dpr` is a finite number in `(0, 8]` with at most 4 decimal places
 * (accepts exact binary fractions like `1.0625`, `2.4375`, `2.8125`; rejects
 * float32 artifacts like `2.549999952316284`).
 */
export function isCleanDpr(dpr) {
  if (!isFiniteNumber(dpr) || dpr <= 0 || dpr > 8) return false;
  const rounded = Number(dpr.toFixed(4));
  if (Math.abs(dpr - rounded) > 1e-12) return false;
  const str = String(dpr);
  if (str.includes("e") || str.includes("E")) return false;
  const dot = str.indexOf(".");
  return dot === -1 || str.length - dot - 1 <= 4;
}

const tzValidityCache = new Map();
export function isValidIanaTimezone(tz) {
  if (!isNonEmptyString(tz)) return false;
  const trimmed = tz.trim();
  if (trimmed.toLowerCase() === "auto" || trimmed === "Etc/Unknown") return false;
  if (tzValidityCache.has(trimmed)) return tzValidityCache.get(trimmed);
  let valid = false;
  try {
    new Intl.DateTimeFormat("en-US", { timeZone: trimmed });
    valid = true;
  } catch {
    valid = false;
  }
  tzValidityCache.set(trimmed, valid);
  return valid;
}

export function normalizeBcp47(tag) {
  if (typeof tag !== "string") return "";
  return tag.trim().replace(/_/g, "-").toLowerCase();
}

export function primaryLanguage(tag) {
  const norm = normalizeBcp47(tag);
  return norm ? norm.split("-")[0] : "";
}

export function isConcreteBcp47(tag) {
  if (!isNonEmptyString(tag)) return false;
  const trimmed = tag.trim();
  if (trimmed.toLowerCase() === "auto") return false;
  return /^[a-z]{2,3}(?:-[A-Za-z]{4})?(?:-(?:[A-Z]{2}|\d{3}))?$/i.test(trimmed.replace(/_/g, "-"));
}

/** Extract Apple M-series chip generation (e.g. `4` from `"Apple M4 Pro"`), or `null`. */
export function extractAppleChipGeneration(renderer) {
  if (typeof renderer !== "string") return null;
  const m = renderer.match(/\bApple\s+M(\d+)\b/i);
  return m ? Number(m[1]) : null;
}

export function isValidMacPlatformVersion(pv, renderer = "") {
  if (typeof pv !== "string") return { ok: false, reason: "must be a 3-part macOS version string" };
  const m = pv.match(/^(\d+)\.(\d+)\.(\d+)$/);
  if (!m) return { ok: false, reason: `must be 3-part major.minor.patch, got ${JSON.stringify(pv)}` };
  const major = Number(m[1]);
  if (major < 12) return { ok: false, reason: `macOS major ${major} is below Chrome minimum 12` };
  if (major >= 16 && major <= 25) {
    return { ok: false, reason: `macOS major ${major} never existed (Apple jumped from 15 Sequoia to 26 Tahoe)` };
  }
  const chip = extractAppleChipGeneration(renderer);
  if (chip !== null) {
    if (chip >= 5 && major < 26) {
      return { ok: false, reason: `Apple M${chip} requires macOS >= 26.0.0, got ${pv}` };
    }
    if (chip === 4 && major < 15) {
      return { ok: false, reason: `Apple M4 requires macOS >= 15.0.0, got ${pv}` };
    }
  }
  return { ok: true };
}

/**
 * Inspect `fonts` and `fonts_local` entries for cross-OS font leaks, Android OEM font
 * cross-contamination, empty/non-string entries, and duplicate `fonts_local` names.
 */
export function findCrossOsFontIssues(config, platform, stem = null) {
  const issues = [];
  if (!platform) return issues;

  for (const field of ["fonts", "fonts_local"]) {
    if (!(field in config) || config[field] === undefined || config[field] === null) continue;
    const raw = config[field];
    if (!Array.isArray(raw)) {
      issues.push({
        rule: "fonts-invalid",
        path: field,
        message: `"${field}" must be an array of font names or alias groups`,
      });
      continue;
    }

    const seenLocal = new Set();
    const flatNames = [];
    for (let i = 0; i < raw.length; i++) {
      const entry = raw[i];
      const names = Array.isArray(entry) ? entry : [entry];
      if (names.length === 0) {
        issues.push({
          rule: "fonts-invalid",
          path: `${field}[${i}]`,
          message: `"${field}[${i}]" must not be an empty alias group`,
        });
        continue;
      }
      for (const name of names) {
        if (!isNonEmptyString(name)) {
          issues.push({
            rule: "fonts-invalid",
            path: `${field}[${i}]`,
            message: `"${field}[${i}]" contains an empty or non-string font name`,
          });
          continue;
        }
        const trimmed = name.trim();
        flatNames.push(trimmed);
        if (field === "fonts_local") {
          const low = trimmed.toLowerCase();
          if (seenLocal.has(low)) {
            issues.push({
              rule: "fonts-duplicate-local",
              path: field,
              message: `Duplicate font "${trimmed}" in "${field}"`,
            });
          } else {
            seenLocal.add(low);
          }
        }
        for (const [ownerOs, patterns] of Object.entries(OS_EXCLUSIVE_FONT_PATTERNS)) {
          if (ownerOs === platform) continue;
          if (patterns.some((re) => re.test(trimmed))) {
            issues.push({
              rule: "cross-os-font-leak",
              path: field,
              message: `${platform} template leaks ${ownerOs}-exclusive font "${trimmed}" in "${field}"`,
            });
          }
        }
      }
    }

    // Android OEM-exclusive system fonts must not leak onto a different OEM device.
    if (platform === "Android" && field === "fonts" && stem) {
      const lowerStem = stem.toLowerCase();
      const isXiaomi = /(?:^|-)(?:xiaomi|redmi|poco)(?:-|$)/.test(lowerStem);
      const isSamsung = /(?:^|-)samsung(?:-|$)/.test(lowerStem);
      const isBbk = /(?:^|-)(?:oppo|oneplus|realme)(?:-|$)/.test(lowerStem);
      if (!isXiaomi && flatNames.some((n) => /^miclock(?:-|$)/i.test(n))) {
        issues.push({
          rule: "cross-os-font-leak",
          path: field,
          message: `Non-Xiaomi Android template "${stem}" leaks Xiaomi MIUI "miclock" font family`,
        });
      }
      if (!isSamsung && flatNames.some((n) => /^sec-(?:no-flip|num|num-fixed)$/i.test(n))) {
        issues.push({
          rule: "cross-os-font-leak",
          path: field,
          message: `Non-Samsung Android template "${stem}" leaks Samsung OneUI "sec-*" font family`,
        });
      }
      if (!isBbk && flatNames.some((n) => /^(?:op-sans|osans-)/i.test(n))) {
        issues.push({
          rule: "cross-os-font-leak",
          path: field,
          message: `Non-OPPO/OnePlus/Realme Android template "${stem}" leaks ColorOS/OxygenOS font family`,
        });
      }
    }
  }
  return issues;
}

export function isValidAndroidPlatformVersion(pv) {
  if (typeof pv !== "string") return false;
  const m = pv.match(/^(\d+)\.0\.0$/);
  if (!m) return false;
  const major = Number(m[1]);
  return major >= 10 && major <= 17;
}

export function isValidLinuxPlatformVersion(pv) {
  if (pv === "") return true;
  if (typeof pv !== "string") return false;
  const m = pv.match(/^(\d+)\.(\d+)\.(\d+)$/);
  if (!m) return false;
  const major = Number(m[1]);
  return major >= 4 && major <= 7;
}

/** Infer canonical lowercase GPU vendor from WebGL vendor/renderer strings. */
export function inferWebglVendor(vendor = "", renderer = "") {
  const combined = `${vendor} ${renderer}`.toLowerCase();
  if (/\bnvidia\b/.test(combined)) return "nvidia";
  if (/\bqualcomm\b|\badreno\b/.test(combined)) return "qualcomm";
  if (/\bapple\b/.test(combined)) return "apple";
  if (/\bamd\b|\bati\b|\bradeon\b/.test(combined)) return "amd";
  if (/\bintel\b/.test(combined)) return "intel";
  if (/\barm\b|\bmali\b/.test(combined)) return "arm";
  if (/\bimagination\b|\bpowervr\b|\bimgtec\b/.test(combined)) return "imgtec";
  if (/\bsamsung\b|\bxclipse\b/.test(combined)) return "samsung";
  if (/\bswiftshader\b|\bllvmpipe\b/.test(combined)) return "google";
  return null;
}

export function isAdrenoGpu(webgl, webgpu) {
  if (typeof webgpu?.vendor === "string" && webgpu.vendor.toLowerCase() === "qualcomm") return true;
  if (typeof webgpu?.architecture === "string" && /adreno/i.test(webgpu.architecture)) return true;
  const text = `${webgl?.vendor ?? ""} ${webgl?.renderer ?? ""}`;
  return /qualcomm|adreno/i.test(text);
}

/**
 * Validate a single fingerprint template object against all ShardX schema and
 * anti-bot hardware/geometry/locale invariants.
 */
export function validateTemplate(config, meta = {}) {
  const errors = [];
  const warnings = [];
  const file = meta.filename ?? (typeof config?.name === "string" ? `${config.name}.json` : "<inline>");
  const stem = meta.stem ?? (meta.filename ? basename(meta.filename, extname(meta.filename)) : null);

  const err = (rule, message, path = "") => errors.push({ file, rule, message, ...(path ? { path } : {}) });
  const warn = (rule, message, path = "") => warnings.push({ file, rule, message, ...(path ? { path } : {}) });

  if (!isPlainObject(config)) {
    err("json-root-object", "Template root must be a JSON object");
    return { errors, warnings, platform: null };
  }

  // ---- 1. Top-level structure & chrome.dll parser hygiene ----
  for (const key of Object.keys(config)) {
    if (FORBIDDEN_TEMPLATE_TOP_LEVEL_KEYS.has(key)) {
      err(
        key === "_meta" ? "no-stray-meta" : "forbidden-top-level-key",
        `Shared library template must not contain top-level "${key}"`,
        key,
      );
    } else if (!ALLOWED_TEMPLATE_TOP_LEVEL_KEYS.has(key)) {
      err("unknown-top-level-key", `Top-level key "${key}" is not parsed by ShardX chrome.dll`, key);
    }
  }

  for (const key of REQUIRED_TEMPLATE_TOP_LEVEL_KEYS) {
    if (!(key in config) || config[key] === null || config[key] === undefined) {
      err("required-top-level-key", `Missing required top-level key "${key}"`, key);
    }
  }

  if (!isNonEmptyString(config.name)) {
    err("name-required", `"name" must be a non-empty string`, "name");
  } else {
    if (stem !== null && config.name !== stem) {
      err("name-matches-filename", `"name" (${JSON.stringify(config.name)}) must match filename stem (${JSON.stringify(stem)})`, "name");
    }
    if (RETIRED_TEMPLATE_IDS.has(config.name)) {
      err("retired-template-id", `Template ID "${config.name}" is retired and must not be shipped`, "name");
    }
  }
  if (stem !== null && RETIRED_TEMPLATE_IDS.has(stem) && config.name !== stem) {
    err("retired-template-id", `Filename stem "${stem}" is a retired template ID`, "name");
  }

  const nav = isPlainObject(config.navigator) ? config.navigator : null;
  const ch = isPlainObject(config.client_hints) ? config.client_hints : null;
  const screen = isPlainObject(config.screen) ? config.screen : null;
  const win = isPlainObject(config.window) ? config.window : null;
  const webgl = isPlainObject(config.webgl) ? config.webgl : null;
  const webgpu = isPlainObject(config.webgpu) ? config.webgpu : null;
  const audio = isPlainObject(config.audio) ? config.audio : null;
  const conn = isPlainObject(config.connection) ? config.connection : null;
  const storageEst = isPlainObject(config.storage_estimate) ? config.storage_estimate : null;
  const webauthn = isPlainObject(config.webauthn) ? config.webauthn : null;
  const memory = isPlainObject(config.memory) ? config.memory : null;
  const battery = isPlainObject(config.battery) ? config.battery : null;
  const mediaDevices = isPlainObject(config.media_devices) ? config.media_devices : null;
  const speech = isPlainObject(config.speech) ? config.speech : null;
  const noise = isPlainObject(config.noise) ? config.noise : null;
  const tls = isPlainObject(config.tls) ? config.tls : null;

  for (const [k, obj] of [
    ["navigator", nav],
    ["client_hints", ch],
    ["screen", screen],
    ["window", win],
    ["webgl", webgl],
    ["audio", audio],
    ["connection", conn],
    ["storage_estimate", storageEst],
    ["webauthn", webauthn],
    ["memory", memory],
    ["battery", battery],
    ["media_devices", mediaDevices],
    ["speech", speech],
    ["noise", noise],
    ["tls", tls],
  ]) {
    if (k in config && config[k] !== null && config[k] !== undefined && !obj) {
      err("invalid-section-type", `"${k}" must be a JSON object`, k);
    }
  }

  // Parser-ignored `connection.save_data`
  if (conn && "save_data" in conn) {
    err("ignored-connection-save-data", `"connection.save_data" is ignored by chrome.dll and must be removed`, "connection.save_data");
  }

  // Battery time hygiene (`FindDouble` fails on string `"Infinity"`)
  if (battery) {
    for (const key of ["charging_time", "discharging_time"]) {
      if (key in battery && battery[key] !== null && battery[key] !== undefined) {
        if (typeof battery[key] === "string") {
          err("invalid-battery-time", `"battery.${key}" must not be a string (${JSON.stringify(battery[key])}); use null or a finite number >= 0`, `battery.${key}`);
        } else if (!isFiniteNumber(battery[key]) || battery[key] < 0) {
          err("invalid-battery-time", `"battery.${key}" must be null or a finite number >= 0, got ${JSON.stringify(battery[key])}`, `battery.${key}`);
        }
      }
    }
    if ("level" in battery && battery.level !== null && battery.level !== undefined) {
      if (!isFiniteNumber(battery.level) || battery.level < 0 || battery.level > 1) {
        err("invalid-battery-level", `"battery.level" must be in [0, 1], got ${JSON.stringify(battery.level)}`, "battery.level");
      }
    }
    if ("charging" in battery && typeof battery.charging !== "boolean") {
      err("invalid-battery-charging", `"battery.charging" must be a boolean`, "battery.charging");
    }
    if ("laptop" in battery && typeof battery.laptop !== "boolean") {
      err("invalid-battery-laptop", `"battery.laptop" must be a boolean`, "battery.laptop");
    }
    if (battery.charging === true && battery.discharging_time !== null && battery.discharging_time !== undefined) {
      err(
        "battery-state-inconsistent",
        `"battery.discharging_time" must be null when "battery.charging" is true, got ${JSON.stringify(battery.discharging_time)}`,
        "battery.discharging_time",
      );
    }
    if (battery.charging === false && battery.charging_time !== null && battery.charging_time !== undefined) {
      err(
        "battery-state-inconsistent",
        `"battery.charging_time" must be null when "battery.charging" is false, got ${JSON.stringify(battery.charging_time)}`,
        "battery.charging_time",
      );
    }
  }

  // Storage estimate, audio, memory, media_devices, tls basics
  if (storageEst) {
    if (!isFiniteNumber(storageEst.quota_gb) || storageEst.quota_gb <= 0) {
      err("storage-estimate-invalid", `"storage_estimate.quota_gb" must be a finite number > 0`, "storage_estimate.quota_gb");
    }
  }
  if (audio) {
    if (!VALID_AUDIO_SAMPLE_RATES.has(audio.sample_rate)) {
      err("audio-invalid", `"audio.sample_rate" must be a valid WebAudio sample rate (44100/48000/...), got ${JSON.stringify(audio.sample_rate)}`, "audio.sample_rate");
    }
    if (!isPositiveInt(audio.channel_count) || audio.channel_count > 8) {
      err("audio-invalid", `"audio.channel_count" must be an integer in 1..8, got ${JSON.stringify(audio.channel_count)}`, "audio.channel_count");
    }
  }
  if (memory && (!isFiniteNumber(memory.heap_size_limit) || memory.heap_size_limit <= 0)) {
    err("memory-invalid", `"memory.heap_size_limit" must be a positive finite number`, "memory.heap_size_limit");
  }
  if (mediaDevices) {
    for (const k of ["audio_input_count", "audio_output_count", "video_input_count"]) {
      if (!isNonNegInt(mediaDevices[k])) {
        err("media-devices-invalid", `"media_devices.${k}" must be a non-negative integer`, `media_devices.${k}`);
      }
    }
    if (isNonNegInt(mediaDevices.audio_output_count) && mediaDevices.audio_output_count < 1) {
      err("media-devices-coherence", `"media_devices.audio_output_count" must be >= 1`, "media_devices.audio_output_count");
    }
    if (
      isNonNegInt(mediaDevices.video_input_count) &&
      mediaDevices.video_input_count > 0 &&
      isNonNegInt(mediaDevices.audio_input_count) &&
      mediaDevices.audio_input_count === 0
    ) {
      err(
        "media-devices-coherence",
        `Profile with camera (video_input_count=${mediaDevices.video_input_count}) must have audio_input_count >= 1`,
        "media_devices.audio_input_count",
      );
    }
    if (Array.isArray(mediaDevices.devices)) {
      const seenIds = new Set();
      for (let i = 0; i < mediaDevices.devices.length; i++) {
        const dev = mediaDevices.devices[i];
        if (!isPlainObject(dev)) {
          err("media-devices-invalid", `media_devices.devices[${i}] must be an object`, `media_devices.devices[${i}]`);
          continue;
        }
        const did = typeof dev.deviceId === "string" ? dev.deviceId : typeof dev.device_id === "string" ? dev.device_id : "";
        const gid = typeof dev.groupId === "string" ? dev.groupId : typeof dev.group_id === "string" ? dev.group_id : "";
        const label = typeof dev.label === "string" ? dev.label : "";
        if (SYNTHETIC_MEDIA_DEVICE_RE.test(did) || SYNTHETIC_MEDIA_DEVICE_RE.test(gid) || SYNTHETIC_MEDIA_DEVICE_RE.test(label)) {
          err(
            "media-devices-synthetic-placeholder",
            `media_devices.devices[${i}] contains synthetic placeholder metadata`,
            `media_devices.devices[${i}]`,
          );
        }
        if (did && did !== "default" && did !== "communications") {
          if (did.length < 16 || !/^[a-f0-9]+$/i.test(did)) {
            err(
              "media-devices-id-entropy",
              `media_devices.devices[${i}].deviceId must be a high-entropy hex identifier (>=16 chars), got ${JSON.stringify(did)}`,
              `media_devices.devices[${i}].deviceId`,
            );
          }
          const key = `${dev.kind ?? ""}|${did}`;
          if (seenIds.has(key)) {
            err("media-devices-duplicate-id", `Duplicate media device (${key})`, `media_devices.devices[${i}]`);
          } else {
            seenIds.add(key);
          }
          if (!gid || gid.length < 16 || !/^[a-f0-9]+$/i.test(gid)) {
            err(
              "media-devices-group-invalid",
              `media_devices.devices[${i}].groupId must be a high-entropy hex identifier (>=16 chars)`,
              `media_devices.devices[${i}].groupId`,
            );
          }
        }
      }
    }
  }
  if (tls) {
    if (!Array.isArray(tls.cipher_suites) || tls.cipher_suites.length === 0 || !tls.cipher_suites.every(isPositiveInt)) {
      err("tls-invalid", `"tls.cipher_suites" must be a non-empty array of positive integers`, "tls.cipher_suites");
    }
    if (!Array.isArray(tls.signature_algorithms) || tls.signature_algorithms.length === 0 || !tls.signature_algorithms.every(isPositiveInt)) {
      err("tls-invalid", `"tls.signature_algorithms" must be a non-empty array of positive integers`, "tls.signature_algorithms");
    }
    if (typeof tls.shuffle_extensions !== "boolean") {
      err("tls-invalid", `"tls.shuffle_extensions" must be a boolean`, "tls.shuffle_extensions");
    }
  }

  // ---- 2. Platform, UA, Client Hints & Version Parity ----
  const platform = nav && ALLOWED_PLATFORMS.includes(nav.platform) ? nav.platform : null;
  if (nav && !platform) {
    err("platform-invalid", `"navigator.platform" must be one of ${ALLOWED_PLATFORMS.join(", ")}, got ${JSON.stringify(nav.platform)}`, "navigator.platform");
  }

  if (platform && stem) {
    const prefix = stem.split("-")[0];
    if (prefix in PLATFORM_PREFIX_MAP && PLATFORM_PREFIX_MAP[prefix] !== platform) {
      err("filename-platform-mismatch", `Filename prefix "${prefix}-" implies ${PLATFORM_PREFIX_MAP[prefix]}, but navigator.platform is "${platform}"`, "navigator.platform");
    }
  }

  if (nav && platform) {
    if (!VALID_PLATFORM_VALUES[platform].has(nav.platform_value)) {
      err(
        "platform-value-mismatch",
        `"navigator.platform_value" for ${platform} must be one of [${[...VALID_PLATFORM_VALUES[platform]].join(", ")}], got ${JSON.stringify(nav.platform_value)}`,
        "navigator.platform_value",
      );
    }

    if (nav.vendor !== "Google Inc.") {
      err("navigator-vendor-invalid", `"navigator.vendor" must be "Google Inc.", got ${JSON.stringify(nav.vendor)}`, "navigator.vendor");
    }

    if (!isPositiveInt(nav.hardware_concurrency) || nav.hardware_concurrency < 2 || nav.hardware_concurrency > 128) {
      err("navigator-hardware-invalid", `"navigator.hardware_concurrency" must be an integer in 2..128, got ${JSON.stringify(nav.hardware_concurrency)}`, "navigator.hardware_concurrency");
    }
    if (!VALID_DEVICE_MEMORY.has(nav.device_memory)) {
      err("navigator-hardware-invalid", `"navigator.device_memory" must be a Chromium quantized value (${[...VALID_DEVICE_MEMORY].join("/")}), got ${JSON.stringify(nav.device_memory)}`, "navigator.device_memory");
    } else if (memory && isFiniteNumber(memory.heap_size_limit) && nav.device_memory <= 2 && memory.heap_size_limit >= 4294967296) {
      err(
        "memory-heap-coherence",
        `device_memory=${nav.device_memory} GiB contradicts 4 GiB V8 heap_size_limit (${memory.heap_size_limit})`,
        "memory.heap_size_limit",
      );
    }

    if (mediaDevices && isNonNegInt(mediaDevices.audio_input_count)) {
      const requiresMic = platform === "Android" || battery?.laptop === true;
      if (requiresMic && mediaDevices.audio_input_count < 1) {
        err(
          "media-devices-coherence",
          `${platform === "Android" ? "Android" : `${platform} laptop`} template must have media_devices.audio_input_count >= 1`,
          "media_devices.audio_input_count",
        );
      }
      if (platform === "Android" && isNonNegInt(mediaDevices.video_input_count) && mediaDevices.video_input_count < 1) {
        err("media-devices-coherence", `Android template must have media_devices.video_input_count >= 1`, "media_devices.video_input_count");
      }
    }

    if (platform !== "Android" && battery?.laptop === false && (battery.charging === false || (isFiniteNumber(battery.level) && battery.level < 1))) {
      err(
        "battery-state-inconsistent",
        `Non-laptop ${platform} desktop template must not report discharging battery state`,
        "battery",
      );
    }

    const ua = nav.user_agent;
    if (!isNonEmptyString(ua)) {
      err("ua-missing", `"navigator.user_agent" must be a non-empty string`, "navigator.user_agent");
    } else {
      const expectedUaVer = `Chrome/${EXPECTED_CHROME_MAJOR}.0.0.0`;
      if (!ua.includes(expectedUaVer)) {
        err("ua-version-mismatch", `"navigator.user_agent" must contain "${expectedUaVer}"`, "navigator.user_agent");
      }
      if (platform === "Windows") {
        if (!ua.includes("Windows NT 10.0; Win64; x64") || /Android|Macintosh|X11|\bMobile\b/.test(ua)) {
          err("ua-platform-mismatch", `Windows UA must contain "Windows NT 10.0; Win64; x64" without other OS/Mobile tokens`, "navigator.user_agent");
        }
      } else if (platform === "macOS") {
        if (!ua.includes("Macintosh; Intel Mac OS X 10_15_7") || /Android|Windows|X11|\bMobile\b/.test(ua)) {
          err("ua-platform-mismatch", `macOS UA must contain "Macintosh; Intel Mac OS X 10_15_7" without other OS/Mobile tokens`, "navigator.user_agent");
        }
      } else if (platform === "Linux") {
        if (!ua.includes("X11; Linux") || /Android|Windows|Macintosh|\bMobile\b/.test(ua)) {
          err("ua-platform-mismatch", `Linux UA must contain "X11; Linux" without other OS/Mobile tokens`, "navigator.user_agent");
        }
      } else if (platform === "Android") {
        if (!ua.includes("Linux; Android 10; K") || /Windows|Macintosh|X11/.test(ua)) {
          err("ua-platform-mismatch", `Android UA must contain Chrome reduced "Linux; Android 10; K" without desktop OS tokens`, "navigator.user_agent");
        }
      }
    }
  }

  let resolvedPlatformVersion = null;
  if (ch && platform) {
    const expectedVer = EXPECTED_VERSIONS_BY_PLATFORM[platform];

    if (ch.brand !== "Google Chrome") {
      err("client-hints-version-parity", `"client_hints.brand" must be "Google Chrome", got ${JSON.stringify(ch.brand)}`, "client_hints.brand");
    }
    if (ch.brand_version !== EXPECTED_CHROME_MAJOR) {
      err("client-hints-version-parity", `"client_hints.brand_version" must be "${EXPECTED_CHROME_MAJOR}", got ${JSON.stringify(ch.brand_version)}`, "client_hints.brand_version");
    }
    if (ch.brand_full_version !== expectedVer.full) {
      err("client-hints-version-parity", `"client_hints.brand_full_version" for ${platform} must be "${expectedVer.full}", got ${JSON.stringify(ch.brand_full_version)}`, "client_hints.brand_full_version");
    }
    if (ch.chrome_build !== EXPECTED_CHROME_BUILD) {
      err("client-hints-version-parity", `"client_hints.chrome_build" must be ${EXPECTED_CHROME_BUILD}, got ${JSON.stringify(ch.chrome_build)}`, "client_hints.chrome_build");
    }
    if (ch.chrome_patch !== expectedVer.patch) {
      err("client-hints-version-parity", `"client_hints.chrome_patch" for ${platform} must be ${expectedVer.patch}, got ${JSON.stringify(ch.chrome_patch)}`, "client_hints.chrome_patch");
    }
    if (ch.grease_brand !== EXPECTED_GREASE.brand) {
      err("client-hints-grease-invalid", `"client_hints.grease_brand" must be "${EXPECTED_GREASE.brand}", got ${JSON.stringify(ch.grease_brand)}`, "client_hints.grease_brand");
    }
    if (ch.grease_version !== EXPECTED_GREASE.version) {
      err("client-hints-grease-invalid", `"client_hints.grease_version" must be "${EXPECTED_GREASE.version}", got ${JSON.stringify(ch.grease_version)}`, "client_hints.grease_version");
    }
    if (ch.grease_full_version !== EXPECTED_GREASE.fullVersion) {
      err("client-hints-grease-invalid", `"client_hints.grease_full_version" must be "${EXPECTED_GREASE.fullVersion}", got ${JSON.stringify(ch.grease_full_version)}`, "client_hints.grease_full_version");
    }

    if (typeof ch.mobile !== "boolean") {
      err("client-hints-mobile-invalid", `"client_hints.mobile" must be a boolean`, "client_hints.mobile");
    } else if (platform !== "Android" && ch.mobile !== false) {
      err("client-hints-mobile-invalid", `Desktop ${platform} template must have "client_hints.mobile": false`, "client_hints.mobile");
    } else if (platform === "Android") {
      const uaHasMobile = typeof nav?.user_agent === "string" && /\bMobile\s+Safari\//.test(nav.user_agent);
      if (ch.mobile !== uaHasMobile) {
        err(
          "ua-mobile-mismatch",
          `Android "client_hints.mobile" (${ch.mobile}) must agree with UA "Mobile" token (${uaHasMobile})`,
          "client_hints.mobile",
        );
      }
      if (screen && isPositiveInt(screen.width) && isPositiveInt(screen.height)) {
        const shortEdge = Math.min(screen.width, screen.height);
        if (shortEdge < ANDROID_TABLET_MIN_SHORT_EDGE && ch.mobile !== true) {
          err(
            "android-phone-mobile-flag",
            `Android phone screen (${screen.width}x${screen.height}, short edge < ${ANDROID_TABLET_MIN_SHORT_EDGE}) must have "client_hints.mobile": true`,
            "client_hints.mobile",
          );
        }
      }
      if (!isNonEmptyString(ch.model)) {
        err("android-model-missing", `Android template must define non-empty "client_hints.model"`, "client_hints.model");
      }
    }

    if (platform !== "Android" && isNonEmptyString(ch.model)) {
      err("client-hints-desktop-model", `Desktop ${platform} template must not set non-empty "client_hints.model" (${JSON.stringify(ch.model)})`, "client_hints.model");
    }
    if ("wow64" in ch) {
      if (typeof ch.wow64 !== "boolean") {
        err("client-hints-wow64-invalid", `"client_hints.wow64" must be a boolean`, "client_hints.wow64");
      } else if (platform !== "Windows" && ch.wow64 === true) {
        err("client-hints-wow64-invalid", `${platform} template must not set "client_hints.wow64": true`, "client_hints.wow64");
      }
    }

    // Architecture / bitness checks
    if (platform === "Windows" || platform === "Linux") {
      if (ch.architecture !== "x86" && ch.architecture !== "arm") {
        err("client-hints-arch-invalid", `${platform} "client_hints.architecture" must be "x86" or "arm", got ${JSON.stringify(ch.architecture)}`, "client_hints.architecture");
      }
      if (ch.bitness !== "64") {
        err("client-hints-bitness-invalid", `${platform} "client_hints.bitness" must be "64", got ${JSON.stringify(ch.bitness)}`, "client_hints.bitness");
      }
    } else if (platform === "macOS") {
      if (ch.architecture !== "arm" && ch.architecture !== "x86") {
        err("client-hints-arch-invalid", `macOS "client_hints.architecture" must be "arm" or "x86", got ${JSON.stringify(ch.architecture)}`, "client_hints.architecture");
      }
      if (extractAppleChipGeneration(webgl?.renderer) !== null && ch.architecture !== "arm") {
        err("client-hints-arch-invalid", `Apple Silicon macOS template must have "client_hints.architecture": "arm"`, "client_hints.architecture");
      }
      if (ch.bitness !== "64") {
        err("client-hints-bitness-invalid", `macOS "client_hints.bitness" must be "64", got ${JSON.stringify(ch.bitness)}`, "client_hints.bitness");
      }
    }

    // Platform version validation + navigator <-> client_hints parity
    const chPv = ch.platform_version;
    const navPv = nav?.platform_version;
    resolvedPlatformVersion = typeof chPv === "string" ? chPv : typeof navPv === "string" ? navPv : null;

    if (typeof chPv !== "string") {
      err("platform-version-invalid", `"client_hints.platform_version" must be a string`, "client_hints.platform_version");
    }
    if (typeof navPv !== "string") {
      err("platform-version-invalid", `"navigator.platform_version" must be a string matching client_hints.platform_version`, "navigator.platform_version");
    }
    if (typeof chPv === "string" && typeof navPv === "string" && chPv !== navPv) {
      err("platform-version-mismatch", `"navigator.platform_version" (${JSON.stringify(navPv)}) must match "client_hints.platform_version" (${JSON.stringify(chPv)})`, "client_hints.platform_version");
    }

    if (typeof chPv === "string") {
      if (platform === "Windows") {
        if (!VALID_WINDOWS_PLATFORM_VERSIONS.has(chPv)) {
          err("platform-version-invalid", `Windows "platform_version" must be one of {10.0.0, 15.0.0, 19.0.0}, got ${JSON.stringify(chPv)}`, "client_hints.platform_version");
        }
      } else if (platform === "macOS") {
        const res = isValidMacPlatformVersion(chPv, webgl?.renderer ?? "");
        if (!res.ok) {
          err("platform-version-invalid", `macOS "platform_version" invalid: ${res.reason}`, "client_hints.platform_version");
        }
      } else if (platform === "Android") {
        if (!isValidAndroidPlatformVersion(chPv)) {
          err("platform-version-invalid", `Android "platform_version" must be 10.0.0..=17.0.0, got ${JSON.stringify(chPv)}`, "client_hints.platform_version");
        }
      } else if (platform === "Linux") {
        if (!isValidLinuxPlatformVersion(chPv)) {
          err("platform-version-invalid", `Linux "platform_version" must be "" or a valid 3-part kernel version (4.x..7.x), got ${JSON.stringify(chPv)}`, "client_hints.platform_version");
        }
      }
    }
  }

  // ---- 3. WebGL <-> WebGPU Hardware Integrity ----
  if (webgl) {
    if (!isNonEmptyString(webgl.vendor)) {
      err("webgl-required-fields", `"webgl.vendor" must be a non-empty string`, "webgl.vendor");
    }
    if (!isNonEmptyString(webgl.renderer)) {
      err("webgl-required-fields", `"webgl.renderer" must be a non-empty string`, "webgl.renderer");
    } else {
      if (SOFTWARE_RENDERER_RE.test(webgl.renderer) || (typeof webgl.vendor === "string" && SOFTWARE_RENDERER_RE.test(webgl.vendor))) {
        err("webgl-software-renderer", `Template must not declare a software rasterizer GPU (${JSON.stringify(webgl.renderer)})`, "webgl.renderer");
      }
      if (platform === "Windows" && /Metal|OpenGL ES|\bMesa\b/i.test(webgl.renderer)) {
        err("webgl-os-backend-mismatch", `Windows template has non-Windows WebGL renderer (${JSON.stringify(webgl.renderer)})`, "webgl.renderer");
      } else if (platform === "macOS" && /Direct3D|D3D11|OpenGL ES|\bMesa\b/i.test(webgl.renderer)) {
        err("webgl-os-backend-mismatch", `macOS template has non-macOS WebGL renderer (${JSON.stringify(webgl.renderer)})`, "webgl.renderer");
      } else if (platform === "Linux" && /Direct3D|D3D11|\bMetal\b|OpenGL ES/i.test(webgl.renderer)) {
        err("webgl-os-backend-mismatch", `Linux template has non-Linux WebGL renderer (${JSON.stringify(webgl.renderer)})`, "webgl.renderer");
      } else if (platform === "Android" && /Direct3D|D3D11|\bMetal\b|PCIe|SSE2/i.test(webgl.renderer)) {
        err("webgl-os-backend-mismatch", `Android template has desktop WebGL renderer (${JSON.stringify(webgl.renderer)})`, "webgl.renderer");
      }
    }
    if ("vendor_masked" in webgl && webgl.vendor_masked !== "WebKit") {
      err("webgl-masked-invalid", `"webgl.vendor_masked" must be "WebKit", got ${JSON.stringify(webgl.vendor_masked)}`, "webgl.vendor_masked");
    }
    if ("renderer_masked" in webgl && webgl.renderer_masked !== "WebKit WebGL") {
      err("webgl-masked-invalid", `"webgl.renderer_masked" must be "WebKit WebGL", got ${JSON.stringify(webgl.renderer_masked)}`, "webgl.renderer_masked");
    }
    if (!isPowerOfTwo(webgl.max_texture_size) || webgl.max_texture_size < 1024) {
      err("webgl-required-fields", `"webgl.max_texture_size" must be a power of 2 >= 1024`, "webgl.max_texture_size");
    }
    if (!isPositiveInt(webgl.max_vertex_attribs)) {
      err("webgl-required-fields", `"webgl.max_vertex_attribs" must be a positive integer`, "webgl.max_vertex_attribs");
    }
    if (isPlainObject(webgl.parameters)) {
      if ("0x0D33" in webgl.parameters && webgl.parameters["0x0D33"] !== webgl.max_texture_size) {
        err(
          "webgl-param-mismatch",
          `webgl.parameters["0x0D33"] (${webgl.parameters["0x0D33"]}) must match webgl.max_texture_size (${webgl.max_texture_size})`,
          "webgl.parameters",
        );
      }
      if ("0x8869" in webgl.parameters && webgl.parameters["0x8869"] !== webgl.max_vertex_attribs) {
        err(
          "webgl-param-mismatch",
          `webgl.parameters["0x8869"] (${webgl.parameters["0x8869"]}) must match webgl.max_vertex_attribs (${webgl.max_vertex_attribs})`,
          "webgl.parameters",
        );
      }
    }
    for (const extKey of ["extensions", "extensions_v2"]) {
      const list = webgl[extKey];
      if (!Array.isArray(list) || list.length === 0 || !list.every(isNonEmptyString)) {
        err("webgl-required-fields", `"webgl.${extKey}" must be a non-empty array of strings`, `webgl.${extKey}`);
      } else {
        if (new Set(list).size !== list.length) {
          err("webgl-duplicate-extensions", `"webgl.${extKey}" contains duplicate extension names`, `webgl.${extKey}`);
        }
        const wrongStage = extKey === "extensions" ? WEBGL2_ONLY_EXTENSIONS : WEBGL1_ONLY_EXTENSIONS;
        const leaked = list.filter((e) => wrongStage.has(e));
        if (leaked.length > 0) {
          err(
            "webgl-extension-stage-mismatch",
            `"webgl.${extKey}" contains wrong-version extensions: ${leaked.join(", ")}`,
            `webgl.${extKey}`,
          );
        }
      }
    }
  }

  // WebGPU presence: required on Windows, macOS, Android; intentionally omitted/null on Linux.
  if (platform && platform !== "Linux" && !webgpu) {
    err("webgpu-required", `${platform} templates must include a "webgpu" object`, "webgpu");
  }
  if ("webgpu" in config && config.webgpu !== null && config.webgpu !== undefined && !webgpu) {
    err("invalid-section-type", `"webgpu" must be a JSON object or null`, "webgpu");
  }

  if (webgpu) {
    if (!isNonEmptyString(webgpu.vendor)) {
      err("webgpu-vendor-missing", `"webgpu.vendor" must be a non-empty string`, "webgpu.vendor");
    } else if (SOFTWARE_RENDERER_RE.test(webgpu.vendor)) {
      err("webgl-software-renderer", `"webgpu.vendor" must not be a software rasterizer (${JSON.stringify(webgpu.vendor)})`, "webgpu.vendor");
    }
    if (typeof webgpu.architecture !== "string") {
      err("webgpu-arch-invalid", `"webgpu.architecture" must be a string`, "webgpu.architecture");
    } else if (SOFTWARE_RENDERER_RE.test(webgpu.architecture)) {
      err("webgl-software-renderer", `"webgpu.architecture" must not be a software rasterizer (${JSON.stringify(webgpu.architecture)})`, "webgpu.architecture");
    }

    // WebGPU <-> WebGL vendor agreement
    if (webgl && isNonEmptyString(webgpu.vendor)) {
      const glVendor = inferWebglVendor(webgl.vendor, webgl.renderer);
      const gpuVendor = webgpu.vendor.trim().toLowerCase();
      if (glVendor && glVendor !== gpuVendor) {
        err(
          "webgpu-webgl-vendor-mismatch",
          `"webgpu.vendor" (${JSON.stringify(gpuVendor)}) disagrees with WebGL vendor/renderer (${JSON.stringify(glVendor)})`,
          "webgpu.vendor",
        );
      }
    }

    // Features validation
    const features = webgpu.features;
    if (!Array.isArray(features) || !features.every(isNonEmptyString)) {
      err("webgpu-features-invalid", `"webgpu.features" must be an array of strings`, "webgpu.features");
    } else {
      if (new Set(features).size !== features.length) {
        err("webgpu-duplicate-features", `"webgpu.features" contains duplicate entries`, "webgpu.features");
      }
      for (const feat of features) {
        if (!KNOWN_WEBGPU_FEATURES.has(feat)) {
          err("webgpu-unknown-feature", `Unknown WebGPU feature "${feat}" (not in ShardX 159 chrome.dll)`, "webgpu.features");
        }
      }

      // Windows 10 MUST NOT carry Windows 11 WebGPU features
      if (platform === "Windows" && resolvedPlatformVersion === "10.0.0") {
        const forbidden = features.filter((f) => WINDOWS11_WEBGPU_FEATURES.has(f));
        if (forbidden.length > 0) {
          err(
            "win10-webgpu-win11-feature",
            `Windows 10 (platform_version="10.0.0") must not carry Win11 WebGPU features: ${forbidden.join(", ")}`,
            "webgpu.features",
          );
        }
      }
      if (features.includes("subgroup-size-control") && !features.includes("subgroups")) {
        err(
          "webgpu-subgroup-dependency",
          `"webgpu.features" cannot advertise "subgroup-size-control" without "subgroups"`,
          "webgpu.features",
        );
      }
    }

    // Subgroup sizes integrity
    const hasSubMin = "subgroupMinSize" in webgpu && webgpu.subgroupMinSize !== undefined;
    const hasSubMax = "subgroupMaxSize" in webgpu && webgpu.subgroupMaxSize !== undefined;
    const subMin = webgpu.subgroupMinSize;
    const subMax = webgpu.subgroupMaxSize;
    const advertisesSubgroups = Array.isArray(features) && (features.includes("subgroups") || features.includes("subgroup-size-control"));

    if (subMin === 0 || subMax === 0) {
      err(
        "webgpu-subgroup-zero",
        `WebGPU subgroupMinSize/subgroupMaxSize must NEVER be 0 (chrome.dll writes >=0 verbatim; got ${subMin}/${subMax})`,
        "webgpu.subgroupMinSize",
      );
    } else if (advertisesSubgroups) {
      if (!isPowerOfTwo(subMin) || subMin < 4 || !isPowerOfTwo(subMax) || subMax < 4) {
        err(
          "webgpu-subgroup-invalid",
          `When "subgroups" is in webgpu.features, subgroupMinSize (${JSON.stringify(subMin)}) and subgroupMaxSize (${JSON.stringify(subMax)}) must be powers of 2 >= 4`,
          "webgpu.subgroupMinSize",
        );
      } else if (subMin > subMax) {
        err(
          "webgpu-subgroup-invalid",
          `subgroupMinSize (${subMin}) must be <= subgroupMaxSize (${subMax})`,
          "webgpu.subgroupMinSize",
        );
      }
    } else if (hasSubMin || hasSubMax) {
      if (!isPowerOfTwo(subMin) || subMin < 4 || !isPowerOfTwo(subMax) || subMax < 4) {
        err(
          "webgpu-subgroup-invalid",
          `Present subgroupMinSize (${JSON.stringify(subMin)}) and subgroupMaxSize (${JSON.stringify(subMax)}) must both be powers of 2 >= 4 (or both omitted when "subgroups" is absent)`,
          "webgpu.subgroupMinSize",
        );
      } else if (subMin > subMax) {
        err(
          "webgpu-subgroup-invalid",
          `subgroupMinSize (${subMin}) must be <= subgroupMaxSize (${subMax})`,
          "webgpu.subgroupMinSize",
        );
      }
    }

    // Architecture-specific subgroup wave-size checks when valid sizes are present
    if (isPowerOfTwo(subMin) && subMin >= 4 && isPowerOfTwo(subMax) && subMax >= 4 && subMin <= subMax) {
      const gpuVendor = typeof webgpu.vendor === "string" ? webgpu.vendor.trim().toLowerCase() : "";
      const gpuArch = typeof webgpu.architecture === "string" ? webgpu.architecture.trim().toLowerCase() : "";

      if (/^rdna-\d+$/.test(gpuArch) && (subMin !== 32 || subMax !== 64)) {
        err(
          "webgpu-subgroup-arch-mismatch",
          `AMD ${gpuArch} must report subgroup sizes 32..64 (Wave32/Wave64), got ${subMin}..${subMax}`,
          "webgpu.subgroupMinSize",
        );
      } else if (/^gcn-\d+$/.test(gpuArch) && (subMin !== 64 || subMax !== 64)) {
        err(
          "webgpu-subgroup-arch-mismatch",
          `AMD ${gpuArch} must report subgroup sizes 64..64 (Wave64), got ${subMin}..${subMax}`,
          "webgpu.subgroupMinSize",
        );
      } else if (gpuVendor === "nvidia" && (subMin !== 32 || subMax !== 32)) {
        err(
          "webgpu-subgroup-arch-mismatch",
          `NVIDIA GPUs must report subgroup sizes 32..32 (Warp32), got ${subMin}..${subMax}`,
          "webgpu.subgroupMinSize",
        );
      } else if (gpuVendor === "apple" && (subMin !== 32 || subMax !== 32)) {
        err(
          "webgpu-subgroup-arch-mismatch",
          `Apple Metal GPUs must report subgroup sizes 32..32 (SIMD32), got ${subMin}..${subMax}`,
          "webgpu.subgroupMinSize",
        );
      }
    }

    // WebGPU limits validation (exact 31 parsed limits, zero null / unparsed keys)
    if (!isPlainObject(webgpu.limits)) {
      err("webgpu-limits-missing", `"webgpu.limits" must be a JSON object`, "webgpu.limits");
    } else {
      for (const [limKey, limVal] of Object.entries(webgpu.limits)) {
        if (UNPARSED_WEBGPU_LIMIT_KEYS.has(limKey)) {
          err(
            "webgpu-unparsed-limit-key",
            `"webgpu.limits.${limKey}" is ignored by ShardX chrome.dll and must be removed`,
            `webgpu.limits.${limKey}`,
          );
        } else if (limVal === null) {
          err("webgpu-limit-null", `"webgpu.limits.${limKey}" must not be null`, `webgpu.limits.${limKey}`);
        } else if (!isFiniteNumber(limVal) || limVal <= 0) {
          err("webgpu-limit-invalid", `"webgpu.limits.${limKey}" must be a positive finite number, got ${JSON.stringify(limVal)}`, `webgpu.limits.${limKey}`);
        }
      }
      for (const stdKey of STANDARD_WEBGPU_LIMIT_KEYS) {
        if (!(stdKey in webgpu.limits)) {
          err("webgpu-limit-missing", `Missing standard WebGPU limit "${stdKey}"`, `webgpu.limits.${stdKey}`);
        }
      }
    }
  }

  // Android mobile GPUs (Adreno, Mali, PowerVR, Xclipse) must NOT advertise desktop BC / S3TC / BPTC / RGTC
  if (platform === "Android") {
    const ruleName = isAdrenoGpu(webgl, webgpu)
      ? "android-adreno-desktop-compression"
      : "android-mobile-desktop-compression";
    if (Array.isArray(webgpu?.features)) {
      const badGpu = webgpu.features.filter((f) => DESKTOP_ADRENO_FORBIDDEN_WEBGPU_FEATURES.has(f) || f.startsWith("texture-compression-bc"));
      if (badGpu.length > 0) {
        err(
          ruleName,
          `Android mobile GPU must not advertise desktop WebGPU BC compression: ${badGpu.join(", ")}`,
          "webgpu.features",
        );
      }
    }
    for (const extKey of ["extensions", "extensions_v2"]) {
      const list = webgl?.[extKey];
      if (Array.isArray(list)) {
        const badGl = list.filter((e) => DESKTOP_ADRENO_FORBIDDEN_WEBGL_EXTS.has(e));
        if (badGl.length > 0) {
          err(
            ruleName,
            `Android mobile GPU must not advertise desktop WebGL compression in ${extKey}: ${badGl.join(", ")}`,
            `webgl.${extKey}`,
          );
        }
      }
    }
  }

  // ---- 4. Screen & Window Geometry ----
  if (screen) {
    const { width, height, avail_width, avail_height, avail_left, avail_top, color_depth, pixel_depth, device_pixel_ratio, color_gamut } = screen;
    const validDims =
      isPositiveInt(width) &&
      isPositiveInt(height) &&
      isPositiveInt(avail_width) &&
      isPositiveInt(avail_height) &&
      isNonNegInt(avail_left) &&
      isNonNegInt(avail_top);

    if (!validDims) {
      err("screen-dimensions-invalid", `screen width/height/avail_width/avail_height must be positive integers and avail_left/avail_top non-negative integers`, "screen");
    } else {
      if (avail_width > width) {
        err("screen-dimensions-invalid", `screen.avail_width (${avail_width}) must be <= screen.width (${width})`, "screen.avail_width");
      }
      if (avail_height > height) {
        err("screen-dimensions-invalid", `screen.avail_height (${avail_height}) must be <= screen.height (${height})`, "screen.avail_height");
      }
      if (avail_left + avail_width > width) {
        err("screen-dimensions-invalid", `screen.avail_left (${avail_left}) + avail_width (${avail_width}) must be <= width (${width})`, "screen.avail_left");
      }
      if (avail_top + avail_height > height) {
        err("screen-dimensions-invalid", `screen.avail_top (${avail_top}) + avail_height (${avail_height}) must be <= height (${height})`, "screen.avail_top");
      }

      // Platform-specific OS chrome inset checks
      if (platform === "Windows") {
        const taskbar = height - avail_height;
        if (resolvedPlatformVersion === "10.0.0") {
          if (taskbar < 40) {
            err("screen-os-chrome-inset", `Windows 10 taskbar inset (height - avail_height = ${taskbar}px) must be >= 40px`, "screen.avail_height");
          }
        } else if (resolvedPlatformVersion === "15.0.0" || resolvedPlatformVersion === "19.0.0") {
          if (taskbar < 48) {
            err("screen-os-chrome-inset", `Windows 11 taskbar inset (height - avail_height = ${taskbar}px) must be >= 48px`, "screen.avail_height");
          }
        } else if (taskbar < 40) {
          err("screen-os-chrome-inset", `Windows taskbar inset (${taskbar}px) must be >= 40px`, "screen.avail_height");
        }
      } else if (platform === "macOS") {
        if (avail_top < 24) {
          err("screen-os-chrome-inset", `macOS menu bar inset (screen.avail_top = ${avail_top}px) must be >= 24px`, "screen.avail_top");
        }
        if (avail_top + avail_height >= height) {
          err("screen-os-chrome-inset", `macOS must have a nonzero Dock inset (avail_top ${avail_top} + avail_height ${avail_height} must be < height ${height})`, "screen.avail_height");
        }
      } else if (platform === "Linux") {
        const panel = height - avail_height;
        if (panel < 24) {
          err("screen-os-chrome-inset", `Linux panel/taskbar inset (height - avail_height = ${panel}px) must be >= 24px`, "screen.avail_height");
        }
      }
    }

    if (!isPositiveInt(color_depth) || !isPositiveInt(pixel_depth) || (color_depth !== 24 && color_depth !== 30) || color_depth !== pixel_depth) {
      err("screen-color-depth-invalid", `screen.color_depth (${color_depth}) and pixel_depth (${pixel_depth}) must both be 24 or 30 and equal`, "screen.color_depth");
    }

    if (!isCleanDpr(device_pixel_ratio)) {
      err("dpr-float32-noise", `screen.device_pixel_ratio (${JSON.stringify(device_pixel_ratio)}) must be a clean decimal in (0, 8] with at most 4 decimal places`, "screen.device_pixel_ratio");
    }

    if (!VALID_COLOR_GAMUTS.has(color_gamut)) {
      err("screen-color-gamut-invalid", `screen.color_gamut must be one of {srgb, p3, rec2020}, got ${JSON.stringify(color_gamut)}`, "screen.color_gamut");
    }
  }

  if (win) {
    const { outer_width, outer_height, inner_width, inner_height } = win;
    const validWin =
      isPositiveInt(outer_width) &&
      isPositiveInt(outer_height) &&
      isPositiveInt(inner_width) &&
      isPositiveInt(inner_height);

    if (!validWin) {
      err("window-geometry-invalid", `window outer/inner width and height must be positive integers`, "window");
    } else {
      if (screen && isPositiveInt(screen.avail_width) && outer_width > screen.avail_width) {
        err("window-geometry-invalid", `window.outer_width (${outer_width}) must be <= screen.avail_width (${screen.avail_width})`, "window.outer_width");
      }
      if (screen && isPositiveInt(screen.avail_height) && outer_height > screen.avail_height) {
        err("window-geometry-invalid", `window.outer_height (${outer_height}) must be <= screen.avail_height (${screen.avail_height})`, "window.outer_height");
      } else if (
        platform &&
        platform !== "Android" &&
        screen &&
        isPositiveInt(screen.avail_height) &&
        screen.avail_height > DESKTOP_WINDOW_OUTER_HEIGHT_MIN_MARGIN_PX &&
        outer_height > screen.avail_height - DESKTOP_WINDOW_OUTER_HEIGHT_MIN_MARGIN_PX
      ) {
        err(
          "window-outer-height-dpr-margin",
          `Desktop window.outer_height (${outer_height}) must leave >= ${DESKTOP_WINDOW_OUTER_HEIGHT_MIN_MARGIN_PX}px margin below screen.avail_height (${screen.avail_height}) to avoid 1.25x DPR frame overflow`,
          "window.outer_height",
        );
      }
      if (inner_width > outer_width) {
        err("window-geometry-invalid", `window.inner_width (${inner_width}) must be <= window.outer_width (${outer_width})`, "window.inner_width");
      }
      if (inner_height >= outer_height) {
        err("window-geometry-invalid", `window.inner_height (${inner_height}) must be strictly < window.outer_height (${outer_height})`, "window.inner_height");
      }

      // Android Chrome browser toolbar + status/nav inset
      if (platform === "Android" && screen && isPositiveInt(screen.height)) {
        const chromeInset = outer_height - inner_height;
        const totalInset = screen.height - inner_height;
        const { min, max } = ANDROID_CHROME_INSET_RANGE;
        if (totalInset < min || totalInset > max) {
          err(
            "screen-os-chrome-inset",
            `Android browser chrome inset (screen.height - inner_height = ${totalInset}px, outer_height - inner_height = ${chromeInset}px) must be within ${min}..=${max}px`,
            "window.inner_height",
          );
        }
      }
    }
  }

  // ---- 5. Locale, Speech, Input, WebAuthn ----
  if (!isValidIanaTimezone(config.timezone)) {
    err("timezone-invalid", `"timezone" must be a concrete valid IANA timezone (not "auto" or "Etc/Unknown"), got ${JSON.stringify(config.timezone)}`, "timezone");
  }

  const navLang = nav?.language;
  if (!isConcreteBcp47(navLang)) {
    err("locale-consistency", `"navigator.language" must be a concrete BCP-47 tag (not "auto"), got ${JSON.stringify(navLang)}`, "navigator.language");
  }
  const icuLocale = config.icu_locale;
  if (!isConcreteBcp47(icuLocale)) {
    err("locale-consistency", `"icu_locale" must be a concrete BCP-47 tag (not "auto"), got ${JSON.stringify(icuLocale)}`, "icu_locale");
  } else if (isConcreteBcp47(navLang) && normalizeBcp47(icuLocale) !== normalizeBcp47(navLang)) {
    err("locale-consistency", `"icu_locale" (${JSON.stringify(icuLocale)}) must match "navigator.language" (${JSON.stringify(navLang)})`, "icu_locale");
  }

  if (nav) {
    const langs = nav.languages;
    if (!Array.isArray(langs) || langs.length === 0 || !langs.every(isConcreteBcp47)) {
      err("locale-consistency", `"navigator.languages" must be a non-empty array of concrete BCP-47 tags`, "navigator.languages");
    } else {
      const normLangs = langs.map(normalizeBcp47);
      if (new Set(normLangs).size !== normLangs.length) {
        err("locale-consistency", `"navigator.languages" must not contain duplicate entries`, "navigator.languages");
      }
      if (isConcreteBcp47(navLang) && normLangs[0] !== normalizeBcp47(navLang)) {
        err("locale-consistency", `"navigator.languages[0]" (${JSON.stringify(langs[0])}) must match "navigator.language" (${JSON.stringify(navLang)})`, "navigator.languages");
      }
    }

    const acceptLang = nav.accept_language;
    if (!isNonEmptyString(acceptLang) || acceptLang.trim().toLowerCase() === "auto") {
      err("locale-consistency", `"navigator.accept_language" must be a non-empty concrete Accept-Language header string`, "navigator.accept_language");
    } else if (isConcreteBcp47(navLang)) {
      const firstToken = acceptLang.split(",")[0].split(";")[0].trim();
      if (normalizeBcp47(firstToken) !== normalizeBcp47(navLang)) {
        err(
          "locale-consistency",
          `First tag of "navigator.accept_language" (${JSON.stringify(firstToken)}) must match "navigator.language" (${JSON.stringify(navLang)})`,
          "navigator.accept_language",
        );
      }
    }
  }

  // Speech voices: required non-empty on ALL 4 OSes; index 0 is the sole default matching navigator.language
  if (speech) {
    const voices = speech.voices;
    if (!Array.isArray(voices) || voices.length === 0) {
      err("speech-voices-empty", `"speech.voices" must be a non-empty array on all platforms (prevents Android as_IN fallback)`, "speech.voices");
    } else {
      let defaultIndices = [];
      const seenVoiceNames = new Set();
      for (let i = 0; i < voices.length; i++) {
        const v = voices[i];
        if (!isPlainObject(v)) {
          err("speech-voice-invalid", `speech.voices[${i}] must be an object`, `speech.voices[${i}]`);
          continue;
        }
        if (!isNonEmptyString(v.name) || !isNonEmptyString(v.lang) || typeof v.local_service !== "boolean" || typeof v.is_default !== "boolean") {
          err("speech-voice-invalid", `speech.voices[${i}] must have string name/lang and boolean local_service/is_default`, `speech.voices[${i}]`);
        } else {
          if (seenVoiceNames.has(v.name)) {
            err("speech-duplicate-voice", `Duplicate speech voice name ${JSON.stringify(v.name)}`, `speech.voices[${i}].name`);
          } else {
            seenVoiceNames.add(v.name);
          }
          if (/[\s_]/.test(v.lang)) {
            err("speech-voice-invalid", `speech.voices[${i}].lang (${JSON.stringify(v.lang)}) must be a clean BCP-47 tag without whitespace or underscores`, `speech.voices[${i}].lang`);
          }
          if (platform) {
            if (v.name.startsWith("Microsoft ")) {
              if (platform !== "Windows" || v.local_service !== true) {
                err(
                  "speech-os-voice-leak",
                  `Windows SAPI voice ${JSON.stringify(v.name)} is invalid on ${platform} (local_service=${v.local_service})`,
                  `speech.voices[${i}]`,
                );
              }
            } else if (/^Google[\s\u00a0]/.test(v.name)) {
              if (v.local_service !== false || platform === "Android") {
                err(
                  "speech-os-voice-leak",
                  `Chrome remote Google voice ${JSON.stringify(v.name)} is invalid on ${platform} (local_service=${v.local_service})`,
                  `speech.voices[${i}]`,
                );
              }
            }
            if (platform === "Linux" && v.local_service === true) {
              err(
                "speech-os-voice-leak",
                `Linux desktop Chrome exposes remote Google voices only; unexpected local voice ${JSON.stringify(v.name)}`,
                `speech.voices[${i}]`,
              );
            }
            if (platform !== "macOS" && v.local_service === true && MACOS_EXCLUSIVE_VOICE_NAMES.has(v.name)) {
              err(
                "speech-os-voice-leak",
                `macOS-exclusive local voice ${JSON.stringify(v.name)} leaked onto ${platform}`,
                `speech.voices[${i}]`,
              );
            }
          }
        }
        if (v.is_default === true) defaultIndices.push(i);
      }
      if (defaultIndices.length !== 1 || defaultIndices[0] !== 0) {
        err(
          "speech-default-index",
          `Only speech.voices[0] may have "is_default": true (ShardX chrome.dll ignores JSON is_default and forces default=(index==0)); found default at indices [${defaultIndices.join(", ")}]`,
          "speech.voices",
        );
      }
      if (isPlainObject(voices[0]) && isNonEmptyString(voices[0].lang) && isConcreteBcp47(navLang)) {
        const voicePrimary = primaryLanguage(voices[0].lang);
        const navPrimary = primaryLanguage(navLang);
        if (voicePrimary !== navPrimary) {
          err(
            "speech-default-lang-mismatch",
            `speech.voices[0].lang (${JSON.stringify(voices[0].lang)}) primary language "${voicePrimary}" must match navigator.language (${JSON.stringify(navLang)}) "${navPrimary}"`,
            "speech.voices[0].lang",
          );
        }
      }

      const hasLocalVoice = voices.some((v) => isPlainObject(v) && v.local_service === true);
      if (hasLocalVoice && (!isPlainObject(voices[0]) || voices[0].local_service !== true)) {
        err(
          "speech-local-first-required",
          `When local OS speech voices (local_service: true) exist, speech.voices[0] must be local_service: true`,
          "speech.voices[0].local_service",
        );
      }

      // Canonical Google remote voice order must be preserved in the remaining remote block
      // after the promoted first remote voice.
      const remoteVoices = voices.filter((v) => isPlainObject(v) && v.local_service === false);
      let prevRemoteRank = -1;
      for (const rv of remoteVoices.slice(1)) {
        const rank = canonicalRemoteVoiceRank(rv);
        if (rank === -1) continue;
        if (rank < prevRemoteRank) {
          err(
            "speech-remote-order-invalid",
            `Remote Google TTS voices after the first remote slot must preserve canonical Chrome ordering (found ${JSON.stringify(rv.name)} out of order)`,
            "speech.voices",
          );
          break;
        }
        prevRemoteRank = rank;
      }

      // Cross-host speech safety: when voices[0] is local_service: true and the list
      // also carries local_service: false cloud voices, ShardX drops foreign local
      // voices on non-matching host OSes and assigns default=(index==0) to the first
      // remaining remote voice. Ensure the first remote voice matches the profile's
      // language (exact BCP-47 -> primary language -> en-US fallback) with is_default: false.
      if (isPlainObject(voices[0]) && voices[0].local_service === true && isConcreteBcp47(navLang)) {
        const firstRemoteIdx = voices.findIndex((v) => isPlainObject(v) && v.local_service === false);
        if (firstRemoteIdx !== -1) {
          const firstRemote = voices[firstRemoteIdx];
          if (firstRemote.is_default !== false) {
            err(
              "speech-remote-first-default",
              `First remote voice speech.voices[${firstRemoteIdx}] must have "is_default": false`,
              `speech.voices[${firstRemoteIdx}].is_default`,
            );
          }
          const remoteWithLang = voices.filter((v) => isPlainObject(v) && v.local_service === false && isNonEmptyString(v.lang));
          if (isNonEmptyString(firstRemote.lang) && remoteWithLang.length > 0) {
            const targetNorm = normalizeBcp47(navLang);
            const targetPrimary = primaryLanguage(navLang);
            const firstRemoteNorm = normalizeBcp47(firstRemote.lang);
            const firstRemotePrimary = primaryLanguage(firstRemote.lang);

            const hasExactRemote = remoteWithLang.some((v) => normalizeBcp47(v.lang) === targetNorm);
            const hasPrimaryRemote = remoteWithLang.some((v) => primaryLanguage(v.lang) === targetPrimary);
            const hasEnUsRemote = remoteWithLang.some((v) => normalizeBcp47(v.lang) === "en-us");

            if (hasExactRemote) {
              if (firstRemoteNorm !== targetNorm) {
                err(
                  "speech-remote-first-lang-mismatch",
                  `First remote voice speech.voices[${firstRemoteIdx}].lang (${JSON.stringify(firstRemote.lang)}) must match exact navigator.language (${JSON.stringify(navLang)}) because an exact remote voice exists`,
                  `speech.voices[${firstRemoteIdx}].lang`,
                );
              }
            } else if (hasPrimaryRemote) {
              if (firstRemotePrimary !== targetPrimary) {
                err(
                  "speech-remote-first-lang-mismatch",
                  `First remote voice speech.voices[${firstRemoteIdx}].lang (${JSON.stringify(firstRemote.lang)}) primary language "${firstRemotePrimary}" must match navigator.language (${JSON.stringify(navLang)}) "${targetPrimary}"`,
                  `speech.voices[${firstRemoteIdx}].lang`,
                );
              }
            } else if (hasEnUsRemote && firstRemoteNorm !== "en-us") {
              err(
                "speech-remote-first-lang-mismatch",
                `First remote voice speech.voices[${firstRemoteIdx}].lang (${JSON.stringify(firstRemote.lang)}) must fall back to "en-US" when no remote voice matches ${JSON.stringify(navLang)}`,
                `speech.voices[${firstRemoteIdx}].lang`,
              );
            }
          }
        }
      }
    }
  }

  // Input / max_touch_points
  if (nav && platform) {
    const tp = nav.max_touch_points;
    if (!isNonNegInt(tp) || tp > 20) {
      err("touch-points-invalid", `"navigator.max_touch_points" must be an integer in 0..20, got ${JSON.stringify(tp)}`, "navigator.max_touch_points");
    } else if (platform === "macOS") {
      if (tp !== 0) {
        err("desktop-touch-points-invalid", `macOS templates must have "navigator.max_touch_points": 0, got ${tp}`, "navigator.max_touch_points");
      }
    } else if (platform === "Windows" || platform === "Linux") {
      const isLaptop = battery?.laptop === true;
      if (!isLaptop && tp !== 0) {
        err(
          "desktop-touch-points-invalid",
          `Non-laptop ${platform} desktop template (battery.laptop !== true) must have "navigator.max_touch_points": 0, got ${tp}`,
          "navigator.max_touch_points",
        );
      }
    } else if (platform === "Android") {
      if (tp < 1) {
        err("android-touch-points-invalid", `Android templates must have "navigator.max_touch_points" >= 1, got ${tp}`, "navigator.max_touch_points");
      }
    }
  }

  // WebAuthn UVPA
  if (webauthn) {
    if (typeof webauthn.uvpa !== "boolean") {
      err("webauthn-invalid", `"webauthn.uvpa" must be a boolean`, "webauthn.uvpa");
    } else if (platform === "Linux" && webauthn.uvpa !== false) {
      err("linux-webauthn-uvpa", `Linux desktop templates must have "webauthn.uvpa": false`, "webauthn.uvpa");
    }
  }

  // Cross-OS font leakage & font-list hygiene
  for (const issue of findCrossOsFontIssues(config, platform, stem)) {
    err(issue.rule, issue.message, issue.path);
  }

  // Noise section sanity (library templates must ship inactive seed=0; runtime assigns per-profile seeds)
  if (noise) {
    for (const [nk, nv] of Object.entries(noise)) {
      if (!isPlainObject(nv) || typeof nv.enabled !== "boolean") {
        err("noise-invalid", `"noise.${nk}" must be an object with boolean "enabled"`, `noise.${nk}`);
      } else if (nv.enabled === true) {
        err("noise-template-enabled", `Shared template "noise.${nk}.enabled" must be false (runtime enables per-profile noise)`, `noise.${nk}.enabled`);
      }
    }
  }

  return { errors, warnings, platform };
}

/**
 * Corpus-level diversity & boilerplate checks across a full template library.
 * `entries` is an array of `{ file, config, platform }`.
 */
export function validateCorpus(entries, options = {}) {
  const minDesktopCorpus = options.minDesktopCorpus ?? DEFAULT_MIN_DESKTOP_CORPUS;
  const strictCorpus = Boolean(options.strictCorpus);
  const errors = [];
  const warnings = [];

  const seenNames = new Map();
  const seenFingerprints = new Map();
  for (const entry of entries) {
    const name = entry?.config?.name;
    if (isNonEmptyString(name)) {
      if (seenNames.has(name)) {
        errors.push({
          file: entry.file,
          rule: "corpus-duplicate-name",
          message: `Duplicate template name "${name}" (already seen in ${seenNames.get(name)})`,
        });
      } else {
        seenNames.set(name, entry.file);
      }
    }
    const cfg = entry?.config;
    if (isPlainObject(cfg)) {
      const sig = JSON.stringify({
        platform: cfg.navigator?.platform ?? null,
        platform_version: cfg.client_hints?.platform_version ?? null,
        cores: cfg.navigator?.hardware_concurrency ?? null,
        mem: cfg.navigator?.device_memory ?? null,
        screen: cfg.screen ?? null,
        window: cfg.window ?? null,
        webgl: cfg.webgl ?? null,
        webgpu: cfg.webgpu ?? null,
        storage: cfg.storage_estimate ?? null,
        audio: cfg.audio ?? null,
        fonts: cfg.fonts ?? null,
        fonts_local: cfg.fonts_local ?? null,
      });
      if (seenFingerprints.has(sig)) {
        const target = strictCorpus ? errors : warnings;
        target.push({
          file: entry.file,
          rule: "corpus-duplicate-fingerprint",
          message: `Template collides on identical hardware/screen/window/WebGL/WebGPU/storage/audio/fonts fingerprint with ${seenFingerprints.get(sig)}`,
        });
      } else {
        seenFingerprints.set(sig, entry.file);
      }
    }
  }

  const desktop = entries.filter((e) => e.platform === "Windows" || e.platform === "macOS" || e.platform === "Linux");
  if (desktop.length >= minDesktopCorpus) {
    // 1. Desktop audio.sample_rate diversity (upstream had 170/170 stuck at 44100 Hz)
    const sampleRates = new Set(desktop.map((e) => e.config?.audio?.sample_rate).filter((v) => v !== undefined));
    if (sampleRates.size === 1) {
      const onlyRate = [...sampleRates][0];
      errors.push({
        file: "<corpus>",
        rule: "corpus-homogeneous-audio-sample-rate",
        message: `100% of desktop templates (${desktop.length}/${desktop.length}) share a single audio.sample_rate (${onlyRate} Hz); diversify across 44100 and 48000 Hz`,
      });
    }

    // 2. Desktop timezone / language boilerplate check
    const tzLangPairs = new Set(
      desktop.map((e) => `${e.config?.timezone ?? ""}|${normalizeBcp47(e.config?.navigator?.language ?? "")}`),
    );
    if (tzLangPairs.size === 1) {
      const onlyPair = [...tzLangPairs][0];
      if (onlyPair === "Europe/Warsaw|pl-pl") {
        errors.push({
          file: "<corpus>",
          rule: "corpus-upstream-warsaw-boilerplate",
          message: `100% of desktop templates (${desktop.length}/${desktop.length}) share the upstream "Europe/Warsaw" + "pl-PL" boilerplate`,
        });
      } else {
        const target = strictCorpus ? errors : warnings;
        target.push({
          file: "<corpus>",
          rule: "corpus-homogeneous-locale-timezone",
          message: `100% of desktop templates (${desktop.length}/${desktop.length}) share identical timezone|language (${onlyPair}); consider diversifying natural desktop locales/timezones`,
        });
      }
    }
  }

  return { errors, warnings };
}

/**
 * Validate every `*.json` fingerprint template in `dir` plus corpus invariants.
 */
export function validateDirectory(dir, options = {}) {
  const allowEmpty = Boolean(options.allowEmpty);
  const skipCorpus = Boolean(options.skipCorpus);
  const errors = [];
  const warnings = [];
  const files = [];
  const byPlatform = { Windows: 0, macOS: 0, Linux: 0, Android: 0, unknown: 0 };

  let dirEntries;
  try {
    const st = statSync(dir);
    if (!st.isDirectory()) {
      errors.push({ file: dir, rule: "dir-not-directory", message: `Path is not a directory: ${dir}` });
      return {
        ok: false,
        dir,
        total: 0,
        passed: 0,
        failed: 0,
        errorCount: errors.length,
        warningCount: 0,
        byPlatform,
        files,
        errors,
        warnings,
        corpusErrors: [],
        corpusWarnings: [],
      };
    }
    dirEntries = readdirSync(dir);
  } catch (e) {
    errors.push({ file: dir, rule: "dir-unreadable", message: `Cannot read directory ${dir}: ${e.message}` });
    return {
      ok: false,
      dir,
      total: 0,
      passed: 0,
      failed: 0,
      errorCount: errors.length,
      warningCount: 0,
      byPlatform,
      files,
      errors,
      warnings,
      corpusErrors: [],
      corpusWarnings: [],
    };
  }

  const jsonFiles = dirEntries
    .filter((name) => name.endsWith(".json"))
    .sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));

  if (jsonFiles.length === 0 && !allowEmpty) {
    errors.push({ file: dir, rule: "dir-empty", message: `No *.json fingerprint templates found in ${dir}` });
  }

  const parsedEntries = [];
  let passed = 0;
  let failed = 0;

  for (const filename of jsonFiles) {
    const fullPath = join(dir, filename);
    const stem = basename(filename, ".json");
    let config;
    try {
      const raw = readFileSync(fullPath, "utf8");
      config = JSON.parse(raw);
    } catch (e) {
      const issue = { file: filename, rule: "json-parse", message: `Invalid JSON: ${e.message}` };
      errors.push(issue);
      files.push({ file: filename, platform: null, ok: false, errors: [issue], warnings: [] });
      byPlatform.unknown += 1;
      failed += 1;
      continue;
    }

    const res = validateTemplate(config, { filename, stem });
    const platKey = res.platform ?? "unknown";
    byPlatform[platKey] = (byPlatform[platKey] ?? 0) + 1;
    parsedEntries.push({ file: filename, config, platform: res.platform });

    if (res.errors.length === 0) passed += 1;
    else failed += 1;

    errors.push(...res.errors);
    warnings.push(...res.warnings);
    files.push({
      file: filename,
      platform: res.platform,
      ok: res.errors.length === 0,
      errors: res.errors,
      warnings: res.warnings,
    });
  }

  const corpus = skipCorpus ? { errors: [], warnings: [] } : validateCorpus(parsedEntries, options);
  const totalErrors = errors.length + corpus.errors.length;
  const totalWarnings = warnings.length + corpus.warnings.length;

  return {
    ok: totalErrors === 0,
    dir,
    total: jsonFiles.length,
    passed,
    failed,
    errorCount: totalErrors,
    warningCount: totalWarnings,
    byPlatform,
    files,
    errors,
    warnings,
    corpusErrors: corpus.errors,
    corpusWarnings: corpus.warnings,
  };
}
