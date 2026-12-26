// Pre-launch / engine-boundary fingerprint sanitizer — parity port of
// `sanitize_fingerprint_config()` in the desktop launcher and Python/Rust SDKs.
//
// Guarantees that every profile reaching `chrome.exe` (including legacy saved
// profiles, third-party imports, or raw upstream templates) satisfies all
// anti-bot / Chromium 159 invariants without breaking idempotency.
import { alignSpeechDefaultVoice } from "./autoResolve.js";
import { hostOsName } from "./host.js";
import { acceptLanguageHeader, chromeLanguages } from "./languages.js";
import { configClaimsLinuxDesktop, configClaimsMobile } from "./profile.js";
import { dropWindows11WebGpuFeatures, normalizePlatform } from "./randomize.js";

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);

/** Margin subtracted from `screen.avail_height` when clamping desktop `window.outer_height`.
 *  Windows 1.25x host DPR DIP round-trip inflates non-maximized `outerHeight` by +1..+2 DIPs
 *  (`req % 4 in {0,3}` -> +2; `req % 4 in {1,2}` -> +1), so `avail_height - 2` guarantees
 *  `window.outerHeight <= screen.availHeight` across 1.0x..2.0x DPR for all `avail_height mod 4`. */
export const DESKTOP_OUTER_HEIGHT_MARGIN = 2;

/** Desktop WebGPU compression prefix impossible on mobile Qualcomm Adreno GPUs. */
export const ADRENO_DESKTOP_WEBGPU_PREFIX = "texture-compression-bc";

/** Desktop WebGL compressed texture extensions impossible on mobile Qualcomm Adreno GPUs. */
export const ADRENO_DESKTOP_WEBGL_EXTENSIONS: readonly string[] = [
  "WEBGL_compressed_texture_s3tc",
  "WEBGL_compressed_texture_s3tc_srgb",
  "EXT_texture_compression_bptc",
  "EXT_texture_compression_rgtc",
];

/** Default Chromium 159 GREASE brand/version backfilled on Android profiles that omit them. */
export const ANDROID_GREASE_BRAND = "Not/A)Brand";
export const ANDROID_GREASE_VERSION = "8";
export const ANDROID_GREASE_FULL_VERSION = "8.0.0.0";

const INFINITY_STRINGS = new Set(["infinity", "+infinity", "-infinity", "inf", "+inf", "-inf"]);

function asFiniteNumber(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function asInt(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) ? Math.trunc(v) : 0;
}

function isMobileOrAndroid(cfg: Obj): boolean {
  if (configClaimsMobile(cfg)) return true;
  const nav = cfg["navigator"];
  if (isObj(nav) && typeof nav["platform"] === "string") {
    if (normalizePlatform(nav["platform"]) === "Android") return true;
  }
  return false;
}

function isLinuxDesktop(cfg: Obj): boolean {
  if (isMobileOrAndroid(cfg)) return false;
  if (configClaimsLinuxDesktop(cfg)) return true;
  const nav = cfg["navigator"];
  const ua = isObj(nav) && typeof nav["user_agent"] === "string" ? nav["user_agent"].toLowerCase() : "";
  return ua.includes("x11; linux");
}

function isWindowsDesktop(cfg: Obj): boolean {
  if (isMobileOrAndroid(cfg)) return false;
  const nav = cfg["navigator"];
  if (isObj(nav) && typeof nav["platform"] === "string" && normalizePlatform(nav["platform"]) === "Windows") {
    return true;
  }
  const ua = isObj(nav) && typeof nav["user_agent"] === "string" ? nav["user_agent"].toLowerCase() : "";
  return ua.includes("windows nt");
}

function isMacDesktop(cfg: Obj): boolean {
  if (isMobileOrAndroid(cfg)) return false;
  const nav = cfg["navigator"];
  if (isObj(nav) && typeof nav["platform"] === "string" && normalizePlatform(nav["platform"]) === "macOS") {
    return true;
  }
  const ua = isObj(nav) && typeof nav["user_agent"] === "string" ? nav["user_agent"].toLowerCase() : "";
  return ua.includes("macintosh");
}

function isAdrenoGpu(cfg: Obj): boolean {
  const gl = cfg["webgl"];
  if (isObj(gl)) {
    const renderer = String(gl["renderer"] ?? gl["unmasked_renderer"] ?? "").toLowerCase();
    const vendor = String(gl["vendor"] ?? "").toLowerCase();
    if (renderer.includes("adreno") || vendor.includes("qualcomm")) return true;
  }
  const wgpu = cfg["webgpu"];
  if (isObj(wgpu)) {
    const vendor = String(wgpu["vendor"] ?? "").toLowerCase();
    const arch = String(wgpu["architecture"] ?? "").toLowerCase();
    if (vendor === "qualcomm" || arch.startsWith("adreno")) return true;
  }
  return false;
}

function isDesktopBatteryState(b: Obj): boolean {
  return b["charging"] === true && b["level"] === 1 && b["charging_time"] === 0;
}

function isNonLaptopDesktop(cfg: Obj): boolean {
  if (isMobileOrAndroid(cfg)) return false;
  if (isMacDesktop(cfg)) return true;
  const bat = cfg["battery"];
  if (!isObj(bat)) return false;
  if (bat["laptop"] === false) return true;
  return bat["laptop"] !== true && isDesktopBatteryState(bat);
}

/** Explicit Windows major version (`client_hints.platform_version` over `navigator.platform_version`). */
function windowsMajorVersion(cfg: Obj): number | null {
  const ch = isObj(cfg["client_hints"]) ? cfg["client_hints"] : undefined;
  const nav = isObj(cfg["navigator"]) ? cfg["navigator"] : undefined;
  const ver = [ch?.["platform_version"], nav?.["platform_version"]]
    .find((v): v is string => typeof v === "string" && v.trim() !== "");
  if (!ver) return null;
  const head = ver.trim().split(".")[0];
  return /^\d+$/.test(head) ? Number(head) : null;
}

/** Minimum Windows taskbar height: 48px on Windows 11 (`major >= 13`), 40px on Windows 10. */
export function windowsMinTaskbarHeight(cfg: Obj): number {
  const major = windowsMajorVersion(cfg);
  return major !== null && major >= 13 ? 48 : 40;
}

function isDesktopAdrenoWebglExt(ext: unknown): boolean {
  if (typeof ext !== "string") return false;
  const lower = ext.toLowerCase();
  return lower.startsWith("webgl_compressed_texture_s3tc")
    || ADRENO_DESKTOP_WEBGL_EXTENSIONS.some((e) => e.toLowerCase() === lower);
}

/**
 * Mutates `config` in place to enforce all fingerprint integrity invariants.
 * Idempotent: returns `true` if any field was modified, `false` otherwise.
 */
export function sanitizeFingerprintConfig(
  config: Record<string, unknown>,
  hostOs: string = hostOsName(),
): boolean {
  if (!isObj(config)) return false;
  let changed = false;
  const mobile = isMobileOrAndroid(config);

  // 1. WebGPU: strip null limits, remove 0/0 subgroups (+ subgroup features), fix RDNA-2 (64,64)->(32,64),
  //    and strip Win11-only WebGPU features on Win10 profiles.
  const wgpu = config["webgpu"];
  if (isObj(wgpu)) {
    const limits = wgpu["limits"];
    if (isObj(limits)) {
      for (const k of Object.keys(limits)) {
        if (limits[k] === null) {
          delete limits[k];
          changed = true;
        }
      }
    }

    const minSg = asFiniteNumber(wgpu["subgroupMinSize"]);
    const maxSg = asFiniteNumber(wgpu["subgroupMaxSize"]);
    if ((minSg !== null && minSg <= 0) || (maxSg !== null && maxSg <= 0)) {
      if ("subgroupMinSize" in wgpu) { delete wgpu["subgroupMinSize"]; changed = true; }
      if ("subgroupMaxSize" in wgpu) { delete wgpu["subgroupMaxSize"]; changed = true; }
      const feats = wgpu["features"];
      if (Array.isArray(feats)) {
        const kept = feats.filter((f) => f !== "subgroups" && f !== "subgroup-size-control");
        if (kept.length !== feats.length) {
          feats.splice(0, feats.length, ...kept);
          changed = true;
        }
      }
    } else if (
      typeof wgpu["architecture"] === "string"
      && wgpu["architecture"].toLowerCase() === "rdna-2"
      && minSg === 64
      && maxSg === 64
    ) {
      wgpu["subgroupMinSize"] = 32;
      changed = true;
    }
  }
  if (dropWindows11WebGpuFeatures(config)) changed = true;

  // 2. Mobile Adreno: strip desktop WebGPU BC compression and desktop WebGL S3TC/BPTC/RGTC extensions.
  if (mobile && isAdrenoGpu(config)) {
    if (isObj(wgpu) && Array.isArray(wgpu["features"])) {
      const feats = wgpu["features"] as unknown[];
      const kept = feats.filter(
        (f) => !(typeof f === "string" && f.toLowerCase().startsWith(ADRENO_DESKTOP_WEBGPU_PREFIX)),
      );
      if (kept.length !== feats.length) {
        feats.splice(0, feats.length, ...kept);
        changed = true;
      }
    }
    const gl = config["webgl"];
    if (isObj(gl)) {
      for (const key of ["extensions", "extensions_v2"] as const) {
        const list = gl[key];
        if (Array.isArray(list)) {
          const kept = list.filter((e) => !isDesktopAdrenoWebglExt(e));
          if (kept.length !== list.length) {
            list.splice(0, list.length, ...kept);
            changed = true;
          }
        }
      }
    }
  }

  // 3. Mobile Android required metadata backfill: navigator.vendor, client_hints.grease_*,
  //    screen.color_gamut, navigator.languages / accept_language / icu_locale, and 60-voice speech.
  if (mobile) {
    const nav = isObj(config["navigator"])
      ? (config["navigator"] as Obj)
      : ((config["navigator"] = {}) as Obj);
    if (typeof nav["vendor"] !== "string" || nav["vendor"].trim() === "") {
      nav["vendor"] = "Google Inc.";
      changed = true;
    }

    const ch = isObj(config["client_hints"])
      ? (config["client_hints"] as Obj)
      : ((config["client_hints"] = {}) as Obj);
    if (typeof ch["grease_brand"] !== "string" || ch["grease_brand"].trim() === "") {
      ch["grease_brand"] = ANDROID_GREASE_BRAND;
      changed = true;
    }
    if (typeof ch["grease_version"] !== "string" || ch["grease_version"].trim() === "") {
      ch["grease_version"] = ANDROID_GREASE_VERSION;
      changed = true;
    }
    if (typeof ch["grease_full_version"] !== "string" || ch["grease_full_version"].trim() === "") {
      const gv = String(ch["grease_version"]).trim() || ANDROID_GREASE_VERSION;
      ch["grease_full_version"] = gv.includes(".") ? gv : `${gv}.0.0.0`;
      changed = true;
    }

    const scr = config["screen"];
    if (isObj(scr) && (typeof scr["color_gamut"] !== "string" || scr["color_gamut"].trim() === "")) {
      scr["color_gamut"] = "srgb";
      changed = true;
    }

    const rawLang = typeof nav["language"] === "string" ? nav["language"].trim() : "";
    let effectiveLang: string;
    if (!rawLang) {
      nav["language"] = "en-US";
      effectiveLang = "en-US";
      changed = true;
    } else if (rawLang.toLowerCase() === "auto") {
      // Keep "auto" sentinel intact for pre-resolve callers while backfilling concrete defaults.
      effectiveLang = "en-US";
    } else {
      effectiveLang = rawLang;
    }

    const langs = chromeLanguages(effectiveLang);
    if (!Array.isArray(nav["languages"]) || nav["languages"].length === 0) {
      nav["languages"] = langs;
      changed = true;
    }
    if (typeof nav["accept_language"] !== "string" || nav["accept_language"].trim() === "") {
      const basis = Array.isArray(nav["languages"]) && nav["languages"].every((x) => typeof x === "string")
        ? (nav["languages"] as string[])
        : langs;
      nav["accept_language"] = acceptLanguageHeader(basis);
      changed = true;
    }
    if (typeof config["icu_locale"] !== "string" || config["icu_locale"].trim() === "") {
      config["icu_locale"] = effectiveLang;
      changed = true;
    }

    // Seed 60-voice Android catalog if absent/empty even when navigator.language is still "auto".
    const speech = config["speech"];
    const hasVoices = isObj(speech) && Array.isArray(speech["voices"]) && speech["voices"].length > 0;
    if (!hasVoices) {
      if (rawLang.toLowerCase() === "auto") {
        nav["language"] = effectiveLang;
        try {
          if (alignSpeechDefaultVoice(config, hostOs)) changed = true;
        } finally {
          nav["language"] = rawLang;
        }
      } else if (alignSpeechDefaultVoice(config, hostOs)) {
        changed = true;
      }
    }
  }

  // Align speech voices whenever concrete navigator.language + voices exist.
  if (alignSpeechDefaultVoice(config, hostOs)) changed = true;

  // 4. Float32 DPR noise rounding (e.g. 2.549999952316284 -> 2.55; preserves exact 1.0625 / 2.625).
  const scr = config["screen"];
  if (isObj(scr)) {
    const dpr = scr["device_pixel_ratio"];
    if (typeof dpr === "number" && Number.isFinite(dpr) && dpr > 0) {
      const rounded = Math.round(dpr * 10000) / 10000;
      if (Math.abs(rounded - dpr) > 1e-12) {
        scr["device_pixel_ratio"] = rounded;
        changed = true;
      }
    }
  }

  // 5. Battery "Infinity" string cleanup & ignored connection.save_data strip.
  const bat = config["battery"];
  if (isObj(bat)) {
    for (const key of ["charging_time", "discharging_time"] as const) {
      const val = bat[key];
      if (typeof val === "string" && INFINITY_STRINGS.has(val.trim().toLowerCase())) {
        bat[key] = null;
        changed = true;
      } else if (typeof val === "number" && !Number.isFinite(val)) {
        bat[key] = null;
        changed = true;
      }
    }
  }
  const conn = config["connection"];
  if (isObj(conn) && "save_data" in conn) {
    delete conn["save_data"];
    changed = true;
  }

  // 6. Clamp navigator.max_touch_points = 0 on non-laptop desktop profiles.
  const nav = config["navigator"];
  if (isObj(nav) && isNonLaptopDesktop(config)) {
    const mtp = asFiniteNumber(nav["max_touch_points"]);
    if (mtp !== null && mtp > 0) {
      nav["max_touch_points"] = 0;
      changed = true;
    }
  }

  // 7. Enforce webauthn.uvpa = false on Linux desktop profiles.
  if (isLinuxDesktop(config)) {
    const wa = isObj(config["webauthn"])
      ? (config["webauthn"] as Obj)
      : ((config["webauthn"] = {}) as Obj);
    if (wa["uvpa"] !== false) {
      wa["uvpa"] = false;
      changed = true;
    }
  }

  // 8. Enforce OS taskbar/Dock insets and window.outer_* <= screen.avail_* geometry invariants.
  if (isObj(scr)) {
    const w = asInt(scr["width"]);
    const h = asInt(scr["height"]);
    if (w > 0 && h > 0) {
      const rawAw = asInt(scr["avail_width"]);
      let aw = rawAw > 0 ? Math.min(rawAw, w) : w;
      if (rawAw > w || ("avail_width" in scr && rawAw <= 0)) {
        scr["avail_width"] = aw;
        changed = true;
      }

      let availTop = asInt(scr["avail_top"]);
      if (availTop < 0 || availTop >= h) {
        availTop = 0;
        scr["avail_top"] = 0;
        changed = true;
      }

      const rawAh = asInt(scr["avail_height"]);
      let ah = rawAh > 0 ? Math.min(rawAh, h) : h;
      if (rawAh > h || ("avail_height" in scr && rawAh <= 0)) {
        scr["avail_height"] = ah;
        changed = true;
      }

      if (!mobile) {
        if (isWindowsDesktop(config)) {
          const minTaskbar = windowsMinTaskbarHeight(config);
          if (h - ah < minTaskbar) {
            ah = Math.max(1, h - minTaskbar);
            scr["avail_height"] = ah;
            if (!("avail_width" in scr)) scr["avail_width"] = aw;
            changed = true;
          }
        } else if (isMacDesktop(config)) {
          if (availTop < 24) {
            availTop = 25;
            scr["avail_top"] = availTop;
            changed = true;
          }
          if (availTop + ah >= h) {
            ah = Math.max(1, h - availTop - 56);
            scr["avail_height"] = ah;
            if (!("avail_width" in scr)) scr["avail_width"] = aw;
            changed = true;
          }
        } else if (isLinuxDesktop(config)) {
          if (h - ah < 24) {
            ah = Math.max(1, h - 32);
            scr["avail_height"] = ah;
            if (!("avail_width" in scr)) scr["avail_width"] = aw;
            changed = true;
          }
        }
      }

      const win = config["window"];
      if (isObj(win)) {
        const ow = asInt(win["outer_width"]);
        const oh = asInt(win["outer_height"]);
        if (ow > 0 && oh > 0) {
          const maxOuterH = mobile ? ah : Math.max(1, ah - DESKTOP_OUTER_HEIGHT_MARGIN);
          const fitOw = Math.min(ow, aw);
          const fitOh = Math.min(oh, maxOuterH);
          const iw = asInt(win["inner_width"]);
          const ih = asInt(win["inner_height"]);
          const clampInner = (inner: number, outer: number, fitted: number): number => {
            if (inner <= 0) return inner;
            const shrunk = fitted < outer ? fitted - Math.max(outer - inner, 0) : inner;
            return Math.min(Math.max(shrunk, 1), fitted);
          };
          const fitIw = clampInner(iw, ow, fitOw);
          const fitIh = clampInner(ih, oh, fitOh);
          if (fitOw !== ow) { win["outer_width"] = fitOw; changed = true; }
          if (fitOh !== oh) { win["outer_height"] = fitOh; changed = true; }
          if (iw > 0 && fitIw !== iw) { win["inner_width"] = fitIw; changed = true; }
          if (ih > 0 && fitIh !== ih) { win["inner_height"] = fitIh; changed = true; }
        }
      }
    }
  }

  return changed;
}
