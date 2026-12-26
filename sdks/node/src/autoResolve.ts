// Resolve `"auto"` sentinels in a profile config — port of
// `resolve_auto_fields` in `src-tauri/src/launch.rs`. Reads the live geo
// (through the bound proxy when present, direct otherwise), falls back to
// the host TZ/locale on failure, then mutates `cfg` in place to write
// concrete timezone / navigator.language / accept_language / languages /
// icu_locale / geolocation values.
import { readlinkSync } from "node:fs";

import { geoCheckVia, type GeoInfo } from "./geo.js";
import { hostOsName } from "./host.js";
import { acceptLanguageHeader, chromeLanguages } from "./languages.js";
import { configClaimsMobile } from "./profile.js";
import type { ParsedProxy } from "./proxy.js";
import { normalizePlatform } from "./randomize.js";


/** ISO-3166 alpha-2 → the language a Chrome there shows.  Ported 1:1 from
 *  launcher's Rust `country_to_locale` (src-tauri/src/space/local/proxy.rs).
 *  Hispanic America is es-419: Chrome has no es-MX/es-PE pack (#214). */
export function countryToLocale(cc: string): string {
  return CC_TO_LOCALE[(cc ?? "").toUpperCase()] ?? "en-US";
}

const ES_419 = ["MX", "AR", "CO", "CL", "PE", "VE", "EC", "BO", "PY", "UY", "CR", "PA", "DO", "GT", "HN", "SV", "NI", "PR", "CU"];
// Chrome has one Arabic pack, "ar", and no regional Arabic in its language list.
const AR = ["SA", "AE", "EG", "IQ", "JO", "KW", "QA", "BH", "OM", "YE", "LY", "SY", "SD", "PS"];

const CC_TO_LOCALE: Record<string, string> = {
  US: "en-US", GB: "en-GB", UK: "en-GB", CA: "en-CA",
  AU: "en-AU", NZ: "en-NZ", IE: "en-IE", ZA: "en-ZA", IN: "en-IN",
  DE: "de-DE", LI: "de-DE", AT: "de-AT", CH: "de-CH",
  FR: "fr-FR", MC: "fr-FR", BE: "fr-BE",
  ES: "es-ES", ...Object.fromEntries(ES_419.map((cc) => [cc, "es-419"])),
  IT: "it-IT", SM: "it-IT", NL: "nl-NL", PL: "pl-PL",
  BR: "pt-BR", PT: "pt-PT", AO: "pt-PT", MZ: "pt-PT",
  RO: "ro-RO", MD: "ro-RO", RU: "ru-RU", BY: "be-BY", UA: "uk-UA",
  TR: "tr-TR", GR: "el-GR", CY: "el-GR",
  CZ: "cs-CZ", SK: "sk-SK", HU: "hu-HU",
  SE: "sv-SE", FI: "fi-FI", NO: "nb-NO", DK: "da-DK",
  EE: "et-EE", LV: "lv-LV", LT: "lt",
  BG: "bg-BG", HR: "hr-HR", SI: "sl-SI", RS: "sr-RS",
  IL: "he-IL",
  ...Object.fromEntries(AR.map((cc) => [cc, "ar"])),
  IR: "fa",
  ID: "id-ID", MY: "ms-MY", PH: "fil-PH", VN: "vi-VN", TH: "th-TH",
  CN: "zh-CN", HK: "zh-HK", TW: "zh-TW",
  JP: "ja-JP", KR: "ko-KR",
};

/** Country → IANA timezone fallback for providers that omit timezone.
 *  Ported 1:1 from launcher's Rust `country_to_timezone`. */
export function countryToTimezone(cc: string): string {
  return CC_TO_TZ[(cc ?? "").toUpperCase()] ?? "UTC";
}

const CC_TO_TZ: Record<string, string> = {
  US: "America/New_York", CA: "America/Toronto",
  GB: "Europe/London", UK: "Europe/London",
  DE: "Europe/Berlin", FR: "Europe/Paris", ES: "Europe/Madrid",
  IT: "Europe/Rome", NL: "Europe/Amsterdam", PL: "Europe/Warsaw",
  PT: "Europe/Lisbon", RO: "Europe/Bucharest", RU: "Europe/Moscow",
  UA: "Europe/Kyiv", TR: "Europe/Istanbul", GR: "Europe/Athens",
  CZ: "Europe/Prague", HU: "Europe/Budapest",
  SE: "Europe/Stockholm", FI: "Europe/Helsinki",
  NO: "Europe/Oslo", DK: "Europe/Copenhagen",
  CH: "Europe/Zurich", AT: "Europe/Vienna",
  BR: "America/Sao_Paulo", AR: "America/Argentina/Buenos_Aires",
  MX: "America/Mexico_City",
  AU: "Australia/Sydney", NZ: "Pacific/Auckland",
  IN: "Asia/Kolkata", ID: "Asia/Jakarta", MY: "Asia/Kuala_Lumpur",
  SG: "Asia/Singapore", TH: "Asia/Bangkok", VN: "Asia/Ho_Chi_Minh",
  CN: "Asia/Shanghai", HK: "Asia/Hong_Kong", TW: "Asia/Taipei",
  JP: "Asia/Tokyo", KR: "Asia/Seoul",
  IL: "Asia/Jerusalem", SA: "Asia/Riyadh", AE: "Asia/Dubai",
  // Every country CC_TO_LOCALE names has a zone here, so none starts on UTC.
  IE: "Europe/Dublin", ZA: "Africa/Johannesburg", LI: "Europe/Vaduz",
  MC: "Europe/Monaco", BE: "Europe/Brussels", SM: "Europe/San_Marino",
  SK: "Europe/Bratislava", MD: "Europe/Chisinau", BY: "Europe/Minsk",
  CY: "Asia/Nicosia", EE: "Europe/Tallinn", LV: "Europe/Riga",
  LT: "Europe/Vilnius", BG: "Europe/Sofia", HR: "Europe/Zagreb",
  SI: "Europe/Ljubljana", RS: "Europe/Belgrade", CO: "America/Bogota",
  CL: "America/Santiago", PE: "America/Lima", VE: "America/Caracas",
  EC: "America/Guayaquil", BO: "America/La_Paz", PY: "America/Asuncion",
  UY: "America/Montevideo", CR: "America/Costa_Rica", PA: "America/Panama",
  DO: "America/Santo_Domingo", GT: "America/Guatemala", HN: "America/Tegucigalpa",
  SV: "America/El_Salvador", NI: "America/Managua", PR: "America/Puerto_Rico",
  CU: "America/Havana", AO: "Africa/Luanda", MZ: "Africa/Maputo",
  EG: "Africa/Cairo", IQ: "Asia/Baghdad", JO: "Asia/Amman",
  KW: "Asia/Kuwait", QA: "Asia/Qatar", BH: "Asia/Bahrain",
  OM: "Asia/Muscat", YE: "Asia/Aden", LY: "Africa/Tripoli",
  SY: "Asia/Damascus", SD: "Africa/Khartoum", PS: "Asia/Hebron",
  IR: "Asia/Tehran", PH: "Asia/Manila",
};

export function hasAutoFields(cfg: Record<string, unknown>): boolean {
  if (cfg["timezone"] === "auto") return true;
  const nav = cfg["navigator"] as Record<string, unknown> | undefined;
  if (nav && nav["language"] === "auto") return true;
  const geo = cfg["geolocation"] as Record<string, unknown> | undefined;
  if (geo && typeof geo === "object" && geo["mode"] === "auto") return true;
  return false;
}

const IANA_TZ_RE = /^(?:UTC|GMT|[A-Za-z][A-Za-z0-9_+-]*(?:\/[A-Za-z0-9_+-]+)+)$/;

function isValidIanaTz(tz: string): boolean {
  const t = tz.trim();
  return Boolean(t && t.length <= 64 && t.toLowerCase() !== "auto" && !t.includes("..") && IANA_TZ_RE.test(t));
}

function hostTimezone(): string | null {
  const tz = (process.env.TZ ?? "").trim();
  if (tz && isValidIanaTz(tz)) return tz;
  try {
    const target = readlinkSync("/etc/localtime");
    for (const prefix of ["/usr/share/zoneinfo/", "/var/db/timezone/zoneinfo/"]) {
      const i = target.indexOf(prefix);
      if (i >= 0) {
        const extracted = target.slice(i + prefix.length).trim();
        if (isValidIanaTz(extracted)) return extracted;
      }
    }
  } catch { /* not a symlink / not unix */ }
  try {
    const resolved = Intl.DateTimeFormat().resolvedOptions().timeZone || "";
    if (isValidIanaTz(resolved)) return resolved;
  } catch { /* ignore */ }
  return null;
}

/** Extract BCP-47 locale using POSIX precedence ($LC_ALL > $LC_MESSAGES > $LANG),
 *  stripping `.charset` and `@modifier` (e.g. `"sr_RS@latin"` -> `"sr-RS"`). */
export function hostLocaleFrom(env: Record<string, string | undefined>): string | null {
  for (const key of ["LC_ALL", "LC_MESSAGES", "LANG"]) {
    const v = env[key];
    if (!v) continue;
    const stripped = v.split(".", 1)[0].split("@", 1)[0].trim().replace(/_/g, "-");
    if (stripped.includes("-")) return stripped;
  }
  return null;
}

function hostLocale(): string {
  return hostLocaleFrom(process.env) ?? "en-US";
}

function normBcp47(tag: string): string {
  const base = tag.trim().split("#", 1)[0].replace(/[_-]+$/, "");
  const normalized = base.replace(/_/g, "-").toLowerCase();
  const parts = normalized.split("-").filter(Boolean);
  if (parts.length === 0) return "";
  const first = parts[0] === "iw" ? "he" : parts[0] === "in" ? "id" : parts[0] === "tl" ? "fil" : parts[0];
  return parts.length === 1 ? first : `${first}-${parts.slice(1).join("-")}`;
}

function primaryLanguage(tag: string): string {
  return normBcp47(tag).split("-")[0] ?? "";
}

/**
 * Full 60-entry Android Google TTS voice catalog matching `ANDROID_TTS_VOICES`
 * in `src-tauri/src/launch.rs` (prevents ShardX's engine from synthesizing its
 * alphabetical fallback table starting with `as_IN`). `en-US` leads `en-*` so
 * primary-language and fallback matches pick `en-US`.
 */
export const ANDROID_TTS_VOICES: ReadonlyArray<readonly [name: string, lang: string]> = [
  ["English United States", "en-US"],
  ["English United Kingdom", "en-GB"],
  ["English Australia", "en-AU"],
  ["English India", "en-IN"],
  ["English Nigeria", "en-NG"],
  ["Arabic", "ar"],
  ["Belarusian Belarus", "be-BY"],
  ["Bulgarian Bulgaria", "bg-BG"],
  ["Bengali Bangladesh", "bn-BD"],
  ["Bengali India", "bn-IN"],
  ["Catalan Spain", "ca-ES"],
  ["Czech Czechia", "cs-CZ"],
  ["Welsh United Kingdom", "cy-GB"],
  ["Danish Denmark", "da-DK"],
  ["German Germany", "de-DE"],
  ["Greek Greece", "el-GR"],
  ["Spanish United States", "es-US"],
  ["Spanish Spain", "es-ES"],
  ["Estonian Estonia", "et-EE"],
  ["Persian Iran", "fa-IR"],
  ["Finnish Finland", "fi-FI"],
  ["Filipino Philippines", "fil-PH"],
  ["French France", "fr-FR"],
  ["French Canada", "fr-CA"],
  ["Hebrew Israel", "he-IL"],
  ["Hindi India", "hi-IN"],
  ["Croatian Croatia", "hr-HR"],
  ["Hungarian Hungary", "hu-HU"],
  ["Indonesian Indonesia", "id-ID"],
  ["Icelandic Iceland", "is-IS"],
  ["Italian Italy", "it-IT"],
  ["Japanese Japan", "ja-JP"],
  ["Korean South Korea", "ko-KR"],
  ["Lithuanian Lithuania", "lt-LT"],
  ["Latvian Latvia", "lv-LV"],
  ["Malay Malaysia", "ms-MY"],
  ["Norwegian Bokmål Norway", "nb-NO"],
  ["Dutch Netherlands", "nl-NL"],
  ["Dutch Belgium", "nl-BE"],
  ["Polish Poland", "pl-PL"],
  ["Portuguese Brazil", "pt-BR"],
  ["Portuguese Portugal", "pt-PT"],
  ["Romanian Romania", "ro-RO"],
  ["Russian Russia", "ru-RU"],
  ["Slovak Slovakia", "sk-SK"],
  ["Slovenian Slovenia", "sl-SI"],
  ["Albanian Albania", "sq-AL"],
  ["Serbian Serbia", "sr-RS"],
  ["Swedish Sweden", "sv-SE"],
  ["Swahili Kenya", "sw-KE"],
  ["Tamil India", "ta-IN"],
  ["Telugu India", "te-IN"],
  ["Thai Thailand", "th-TH"],
  ["Turkish Turkey", "tr-TR"],
  ["Ukrainian Ukraine", "uk-UA"],
  ["Urdu Pakistan", "ur-PK"],
  ["Vietnamese Vietnam", "vi-VN"],
  ["Chinese China", "zh-CN"],
  ["Chinese Hong Kong", "zh-HK"],
  ["Chinese Taiwan", "zh-TW"],
];

function seedAndroidVoices(): Array<Record<string, unknown>> {
  return ANDROID_TTS_VOICES.map(([name, lang]) => ({
    name,
    lang,
    local_service: true,
    is_default: false,
  }));
}

function claimsAndroidOrMobile(cfg: Record<string, unknown>): boolean {
  if (configClaimsMobile(cfg)) return true;
  const nav = cfg["navigator"] as Record<string, unknown> | undefined;
  return typeof nav?.["platform"] === "string" && normalizePlatform(nav["platform"]) === "Android";
}

/**
 * Canonical Chrome remote Google TTS voice order (`local_service: false`),
 * matching Chrome's network speech synthesis extension manifest (`Google Deutsch`
 * first, `Google US English` second, etc.). Normalized lowercase with regular spaces.
 */
export const CANONICAL_GOOGLE_REMOTE_VOICES: readonly string[] = [
  "google deutsch",
  "google us english",
  "google uk english female",
  "google uk english male",
  "google español",
  "google español de estados unidos",
  "google français",
  "google हिन्दी",
  "google bahasa indonesia",
  "google italiano",
  "google 日本語",
  "google 한국의",
  "google nederlands",
  "google polski",
  "google português do brasil",
  "google русский",
  "google 普通话（中国大陆）",
  "google 粤語（香港）",
  "google 國語（臺灣）",
];

const CANONICAL_GOOGLE_REMOTE_RANK = new Map<string, number>(
  CANONICAL_GOOGLE_REMOTE_VOICES.map((name, idx) => [name, idx]),
);

function canonicalGoogleRemoteRank(v: unknown): number {
  if (!v || typeof v !== "object" || Array.isArray(v)) return CANONICAL_GOOGLE_REMOTE_VOICES.length;
  const raw = (v as Record<string, unknown>)["name"];
  if (typeof raw !== "string") return CANONICAL_GOOGLE_REMOTE_VOICES.length;
  const norm = raw.replace(/\u00a0/g, " ").trim().replace(/\s+/g, " ").toLowerCase();
  return CANONICAL_GOOGLE_REMOTE_RANK.get(norm) ?? CANONICAL_GOOGLE_REMOTE_VOICES.length;
}

/** Normalized OS name claimed by `cfg` (`"Windows" | "macOS" | "Linux" | "Android" | ""`). */
export function profileOsName(cfg: Record<string, unknown>): string {
  if (claimsAndroidOrMobile(cfg)) return "Android";
  const nav = cfg["navigator"] as Record<string, unknown> | undefined;
  if (nav && typeof nav["platform"] === "string") {
    const p = normalizePlatform(nav["platform"]);
    if (p) return p;
  }
  const ch = cfg["client_hints"] as Record<string, unknown> | undefined;
  if (ch && typeof ch["platform"] === "string") {
    const p = normalizePlatform(ch["platform"]);
    if (p) return p;
  }
  const ua = typeof nav?.["user_agent"] === "string" ? nav["user_agent"].toLowerCase() : "";
  if (ua.includes("windows nt")) return "Windows";
  if (ua.includes("macintosh")) return "macOS";
  if (ua.includes("x11; linux")) return "Linux";
  return "";
}

/**
 * Align `speech.voices` with `navigator.language`:
 * - Reorders the matched voice to **index 0** (ShardX `chrome.dll` ignores
 *   JSON `is_default` and unconditionally sets `default = (index == 0)`) and
 *   updates `is_default` (`true` at index 0, `false` on others).
 * - Precedence: exact case-insensitive BCP-47 -> primary language prefix ->
 *   `en-US` -> any `en-*`. Never leaves a foreign default (`ru-RU` / `de-DE`)
 *   for unsupported locales.
 * - When `voices[0].local_service === true`:
 *   - Same-OS (`profile_os === host_os`): keeps/restores canonical Chrome remote
 *     Google voice order (`Google Deutsch` first, `Google US English` second, …)
 *     among `local_service: false` voices.
 *   - Cross-OS (`profile_os !== host_os`): promotes the locale-matched remote
 *     voice to the first `local_service: false` slot so hosts that drop
 *     cross-OS local voices never fall back to `Google Deutsch` as default (#81).
 * - On Android / mobile profiles where `speech.voices` is absent or empty,
 *   seeds the full 60-entry `ANDROID_TTS_VOICES` catalog and reorders the
 *   matched locale to index 0 so the engine never falls back to `as_IN`.
 */
export function alignSpeechDefaultVoice(
  cfg: Record<string, unknown>,
  hostOs: string = hostOsName(),
): boolean {
  const nav = cfg["navigator"] as Record<string, unknown> | undefined;
  const rawLang = typeof nav?.["language"] === "string" ? nav["language"].trim() : "";
  if (!rawLang || rawLang.toLowerCase() === "auto") return false;
  const targetNorm = normBcp47(rawLang);
  const targetPrimary = primaryLanguage(rawLang);
  if (!targetPrimary) return false;

  let populated = false;
  let speech = cfg["speech"] as Record<string, unknown> | undefined;
  let voices = speech && typeof speech === "object" && Array.isArray(speech["voices"])
    ? (speech["voices"] as unknown[])
    : null;

  if (!voices || voices.length === 0) {
    if (!claimsAndroidOrMobile(cfg)) return false;
    if (!speech || typeof speech !== "object" || Array.isArray(speech)) {
      speech = {};
      cfg["speech"] = speech;
    }
    voices = seedAndroidVoices();
    speech["voices"] = voices;
    populated = true;
  }

  const voiceLang = (v: unknown): string => {
    if (!v || typeof v !== "object" || Array.isArray(v)) return "";
    const l = (v as Record<string, unknown>)["lang"];
    return typeof l === "string" ? l : "";
  };
  const isLocal = (v: unknown): boolean | null => {
    if (!v || typeof v !== "object" || Array.isArray(v)) return null;
    const ls = (v as Record<string, unknown>)["local_service"];
    return typeof ls === "boolean" ? ls : null;
  };
  const findMatch = (filter: (v: unknown) => boolean): number => {
    let idx = voices!.findIndex((v) => filter(v) && normBcp47(voiceLang(v)) === targetNorm);
    if (idx >= 0) return idx;
    idx = voices!.findIndex((v) => filter(v) && primaryLanguage(voiceLang(v)) === targetPrimary);
    if (idx >= 0) return idx;
    idx = voices!.findIndex((v) => filter(v) && normBcp47(voiceLang(v)) === "en-us");
    if (idx >= 0) return idx;
    return voices!.findIndex((v) => filter(v) && primaryLanguage(voiceLang(v)) === "en");
  };

  const profileOs = profileOsName(cfg);
  const normHostOs = normalizePlatform(hostOs);
  const sameOsDesktop = !claimsAndroidOrMobile(cfg) && Boolean(profileOs && normHostOs && profileOs === normHostOs);
  const hasLocal = voices.some((v) => isLocal(v) === true);

  let targetIdx = -1;
  if (sameOsDesktop && hasLocal) {
    targetIdx = findMatch((v) => isLocal(v) === true);
    if (targetIdx < 0) {
      targetIdx = voices.findIndex((v) => isLocal(v) === true);
    }
  } else {
    targetIdx = findMatch(() => true);
  }
  if (targetIdx < 0) return populated;

  let changed = populated;
  const defaultsOk = Boolean((voices[0] as Record<string, unknown> | undefined)?.["is_default"] === true)
    && voices.slice(1).every((v) => (v as Record<string, unknown> | undefined)?.["is_default"] !== true);

  if (targetIdx !== 0) {
    const [picked] = voices.splice(targetIdx, 1);
    voices.unshift(picked);
    changed = true;
  }

  if (sameOsDesktop) {
    // Same-OS desktop profiles preserve local voices natively; unconditionally
    // keep/restore canonical Chrome remote Google voice order (`Google Deutsch`
    // first, `Google US English` second, ...) among `local_service: false`
    // voices at `i > 0` (#110 Issue 4C).
    const remoteIndices: number[] = [];
    for (let i = 1; i < voices.length; i++) {
      if (isLocal(voices[i]) === false) remoteIndices.push(i);
    }
    if (remoteIndices.length > 1) {
      const tagged = remoteIndices.map((idx, pos) => ({
        pos,
        rank: canonicalGoogleRemoteRank(voices![idx]),
        voice: voices![idx],
      }));
      tagged.sort((a, b) => a.rank - b.rank || a.pos - b.pos);
      if (tagged.some((item, pos) => item.pos !== pos)) {
        for (let i = 0; i < remoteIndices.length; i++) {
          voices[remoteIndices[i]] = tagged[i].voice;
        }
        changed = true;
      }
    }
  } else if (isLocal(voices[0]) === true) {
    // On cross-OS profiles (e.g. macOS on Windows hosts), ShardX hides/drops
    // `local_service: true` voices and assigns `default = (index == 0)` to the
    // first `local_service: false` voice. Promote the locale-matching remote voice
    // to the first `local_service: false` slot so `Google Deutsch [de-DE]` never
    // leaks as default on non-German profiles (#81).
    const firstRemoteIdx = voices.findIndex((v) => isLocal(v) === false);
    if (firstRemoteIdx > 0) {
      const remoteMatchIdx = findMatch((v) => isLocal(v) === false);
      if (remoteMatchIdx > firstRemoteIdx) {
        const [pickedRemote] = voices.splice(remoteMatchIdx, 1);
        voices.splice(firstRemoteIdx, 0, pickedRemote);
        changed = true;
      }
    }
  }

  if (!changed && defaultsOk) return false;

  for (let i = 0; i < voices.length; i++) {
    const item = voices[i];
    if (item && typeof item === "object" && !Array.isArray(item)) {
      (item as Record<string, unknown>)["is_default"] = i === 0;
    }
  }
  return true;
}

export type GeoLookup = (proxy: ParsedProxy | null) => Promise<GeoInfo>;

/**
 * Apply the launcher's "auto" resolution. Returns the GeoInfo that fed the
 * resolution, or null when geo lookup failed and fallback was used.
 * When a proxy is bound and proxy geo fails, falls back to UTC / en-US —
 * never falls back to a direct lookup or host timezone/locale.
 */
export async function resolveAutoFields(
  cfg: Record<string, unknown>,
  proxy: ParsedProxy | null,
  geoLookup: GeoLookup = geoCheckVia,
): Promise<GeoInfo | null> {
  const wantTz = cfg["timezone"] === "auto";
  const nav = cfg["navigator"] as Record<string, unknown> | undefined;
  const wantLang = !!(nav && nav["language"] === "auto");
  const geoCfg = cfg["geolocation"] as Record<string, unknown> | undefined;
  const wantGeo = !!(geoCfg && typeof geoCfg === "object" && geoCfg["mode"] === "auto");
  if (!wantTz && !wantLang && !wantGeo) {
    alignSpeechDefaultVoice(cfg);
    return null;
  }

  let geo: GeoInfo | null = null;
  if (proxy) {
    try { geo = await geoLookup(proxy); } catch { geo = null; }
  } else {
    try { geo = await geoLookup(null); } catch { geo = null; }
  }

  let resolvedTz: string;
  let resolvedLocale: string;
  let lat: number | null;
  let lng: number | null;
  if (geo) {
    // Timezone: always from API. If the provider didn't return one,
    // fall back to the country-code table — NOT the host TZ (would
    // leak the launcher's real zone).
    resolvedTz = geo.timezone || countryToTimezone(geo.countryCode);
    resolvedLocale = countryToLocale(geo.countryCode);
    const hasCoords = !(geo.latitude === 0 && geo.longitude === 0);
    lat = hasCoords ? geo.latitude : null;
    lng = hasCoords ? geo.longitude : null;
  } else if (proxy) {
    // A profile behind a proxy must never fall back to this computer's clock or IP.
    resolvedTz = "UTC";
    resolvedLocale = "en-US";
    lat = null;
    lng = null;
  } else {
    resolvedTz = hostTimezone() ?? "UTC";
    resolvedLocale = hostLocale();
    lat = null;
    lng = null;
  }

  if (wantTz) cfg["timezone"] = resolvedTz;

  if (wantLang) {
    // Chrome's own list for that language, not a fixed English tail (#214).
    const languages = chromeLanguages(resolvedLocale);
    const accept = acceptLanguageHeader(languages);
    const navObj = (cfg["navigator"] ??= {}) as Record<string, unknown>;
    navObj["language"] = resolvedLocale;
    navObj["accept_language"] = accept;
    navObj["languages"] = languages;
    // Always overwrite — matches launch.rs (even hardcoded values are replaced).
    cfg["icu_locale"] = resolvedLocale;
  }

  alignSpeechDefaultVoice(cfg);

  if (wantGeo) {
    if (lat !== null && lng !== null) {
      cfg["geolocation"] = {
        mode: "manual",
        latitude: lat,
        longitude: lng,
        accuracy: 50.0,
      };
    } else {
      delete cfg["geolocation"];
    }
  }

  return geo;
}
