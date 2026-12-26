// Screen strategies — three modes that match what the launcher does in
// `clamp_screen_to_real_display` (`src-tauri/src/lib.rs`):
//
//   "profile"     — keep whatever the fingerprint claims.
//   "cap_to_host" — macOS default. Scale screen/window down if host is
//                   smaller than the FP claim; no-op on size otherwise.
//   "use_host"    — Win/Linux default. Overwrite screen/window with the
//                   host display, keeping/deriving taskbar insets by profile OS.
//
// Non-profile modes sync `device_pixel_ratio` to the host scale when readable,
// and in every mode a window bigger than its screen is fitted (fitWindowToScreen).
import { hostScreenScale, hostScreenSize } from "./host.js";
import { configClaimsMobile } from "./profile.js";
import { normalizePlatform } from "./randomize.js";
import { DESKTOP_OUTER_HEIGHT_MARGIN, windowsMinTaskbarHeight } from "./sanitize.js";

export type ScreenStrategy = "profile" | "cap_to_host" | "use_host";

export function applyScreenStrategy(cfg: Record<string, unknown>, mode: ScreenStrategy | string): boolean {
  // A phone keeps the handset's screen in every mode, as in the launcher (#131).
  if (configClaimsMobile(cfg)) return false;
  const host = mode === "profile" ? null : hostScreenSize();
  const scale = mode === "profile" ? null : hostScreenScale();
  return applyScreenStrategyWithHost(cfg, mode, host, scale);
}

export function applyScreenStrategyWithHost(
  cfg: Record<string, unknown>,
  mode: ScreenStrategy | string,
  host: readonly [number, number] | null,
  hostScale: number | null = null,
): boolean {
  if (configClaimsMobile(cfg)) return false;
  const appliedHost = mode !== "profile" && host !== null;
  if (host) {
    const [hw, hh] = host;
    if (mode === "cap_to_host") capToHost(cfg, hw, hh);
    else if (mode === "use_host") useHost(cfg, hw, hh);
  }
  if (mode !== "profile" && hostScale !== null && Number.isFinite(hostScale) && hostScale > 0) {
    const scr = cfg["screen"];
    if (scr && typeof scr === "object") {
      (scr as Record<string, unknown>)["device_pixel_ratio"] = hostScale;
    }
  }
  fillWindowFromScreen(cfg);
  fitWindowToScreen(cfg);
  return appliedHost;
}

function asInt(v: unknown): number {
  const n = typeof v === "number" ? v : Number(v);
  return Number.isFinite(n) ? Math.floor(n) : 0;
}

/**
 * Derive a desktop `window` block from `screen` when `window` is missing or
 * names no positive outer dimensions — mirrors `fill_window_from_screen` in
 * `src-tauri/src/launch.rs`. Preserves extra keys such as `keep_focus`.
 */
export function fillWindowFromScreen(cfg: Record<string, unknown>): boolean {
  if (configClaimsMobile(cfg)) return false;
  const scr = cfg["screen"] as Record<string, unknown> | undefined;
  if (!scr || typeof scr !== "object" || Array.isArray(scr)) return false;
  const w = asInt(scr["width"]);
  const h = asInt(scr["height"]);
  if (w <= 0 || h <= 0) return false;
  const existing = cfg["window"] as Record<string, unknown> | undefined;
  if (existing && typeof existing === "object" && !Array.isArray(existing)
      && asInt(existing["outer_width"]) > 0 && asInt(existing["outer_height"]) > 0) {
    return false;
  }
  const rawAw = asInt(scr["avail_width"]);
  const rawAh = asInt(scr["avail_height"]);
  const availW = Math.max(1, Math.min(rawAw > 0 ? rawAw : w, w));
  const availH = Math.max(1, Math.min(rawAh > 0 ? rawAh : h, h));
  const outerH = Math.max(availH - DESKTOP_OUTER_HEIGHT_MARGIN, 1);
  const win: Record<string, unknown> = existing && typeof existing === "object" && !Array.isArray(existing)
    ? existing
    : (cfg["window"] = {}) as Record<string, unknown>;
  win["outer_width"] = availW;
  win["outer_height"] = outerH;
  win["inner_width"] = availW;
  win["inner_height"] = Math.max(outerH - 87, 1);
  return true;
}

/**
 * Fitted landscape window size for `--window-size=W,H` when `--shardx-real-screen`
 * is passed (which bypasses the engine's auto-applied `--window-size`). Uses
 * `window.outer_width`/`outer_height`, falling back to `screen.avail_width` ×
 * `screen.avail_height - 2` (`DESKTOP_OUTER_HEIGHT_MARGIN`).
 */
export function realScreenWindowSize(cfg: Record<string, unknown>): readonly [number, number] | null {
  const win = cfg["window"] as Record<string, unknown> | undefined;
  if (win && typeof win === "object" && !Array.isArray(win)) {
    const ow = asInt(win["outer_width"]);
    const oh = asInt(win["outer_height"]);
    if (ow > 0 && oh > 0) return [ow, oh];
  }
  const scr = cfg["screen"] as Record<string, unknown> | undefined;
  if (scr && typeof scr === "object" && !Array.isArray(scr)) {
    const w = asInt(scr["width"]);
    const h = asInt(scr["height"]);
    const rawAw = asInt(scr["avail_width"]);
    const rawAh = asInt(scr["avail_height"]);
    const aw = rawAw > 0 ? (w > 0 ? Math.min(rawAw, w) : rawAw) : w;
    const ah = rawAh > 0 ? (h > 0 ? Math.min(rawAh, h) : rawAh) : h;
    if (aw > 0 && ah > 0) return [aw, Math.max(ah - DESKTOP_OUTER_HEIGHT_MARGIN, 1)];
  }
  return null;
}

/** A window bigger than its screen's work area shrinks to fit (#215), as the launcher's
 *  `fit_window_to_screen`: outer within avail, inner within outer, the browser's chrome kept. */
export function fitWindowToScreen(cfg: Record<string, unknown>): boolean {
  if (configClaimsMobile(cfg)) return false;
  const scr = cfg["screen"] as Record<string, unknown> | undefined;
  const win = cfg["window"] as Record<string, unknown> | undefined;
  if (!scr || typeof scr !== "object" || !win || typeof win !== "object") return false;
  const w = asInt(scr["width"]);
  const h = asInt(scr["height"]);
  const ow = asInt(win["outer_width"]);
  const oh = asInt(win["outer_height"]);
  if (w <= 0 || h <= 0 || ow <= 0 || oh <= 0) return false;
  const aw = Math.min(asInt(scr["avail_width"]) > 0 ? asInt(scr["avail_width"]) : w, w);
  const ah = Math.min(asInt(scr["avail_height"]) > 0 ? asInt(scr["avail_height"]) : h, h);
  const iw = asInt(win["inner_width"]);
  const ih = asInt(win["inner_height"]);
  // A side that does not fit takes the size the launcher derives for it (avail_height - 2
  // avoids Windows 1.25x DPR +2 DIP round-trip overflow when avail_height % 4 == 0).
  const maxOh = Math.max(ah - DESKTOP_OUTER_HEIGHT_MARGIN, 1);
  const fitOw = Math.min(ow, aw);
  const fitOh = oh > maxOh ? maxOh : oh;
  const inner = (i: number, outer: number, fitted: number) => {
    if (i <= 0) return i;
    const shrunk = fitted < outer ? fitted - Math.max(outer - i, 0) : i;
    return Math.min(Math.max(shrunk, 1), fitted);
  };
  const fitIw = inner(iw, ow, fitOw);
  const fitIh = inner(ih, oh, fitOh);
  if (fitOw === ow && fitOh === oh && fitIw === iw && fitIh === ih) return false;
  win["outer_width"] = fitOw;
  win["outer_height"] = fitOh;
  if (iw > 0) win["inner_width"] = fitIw;
  if (ih > 0) win["inner_height"] = fitIh;
  return true;
}

function capToHost(cfg: Record<string, unknown>, hw: number, hh: number): void {
  const scr = cfg["screen"] as Record<string, unknown> | undefined;
  if (!scr || typeof scr !== "object") return;
  const fpW = asInt(scr["width"]);
  const fpH = asInt(scr["height"]);
  if (fpW <= 0 || fpH <= 0) return;
  if (hw >= fpW && hh >= fpH) return;

  const ratio = Math.min(hw / fpW, hh / fpH);
  const newW = Math.max(1, Math.round(fpW * ratio));
  const newH = Math.max(1, Math.round(fpH * ratio));
  const fpAw = asInt(scr["avail_width"])  || fpW;
  const fpAh = asInt(scr["avail_height"]) || fpH;
  const newAw = Math.max(1, Math.round(fpAw * ratio));
  const newAh = Math.max(1, Math.round(fpAh * ratio));

  scr["width"]        = newW;
  scr["height"]       = newH;
  scr["avail_width"]  = newAw;
  scr["avail_height"] = newAh;

  const win = cfg["window"] as Record<string, unknown> | undefined;
  if (win && typeof win === "object") {
    for (const k of ["outer_width", "inner_width", "outer_height", "inner_height"] as const) {
      const v = asInt(win[k]);
      if (v > 0) win[k] = Math.max(1, Math.round(v * ratio));
    }
  }
}

function useHost(cfg: Record<string, unknown>, hw: number, hh: number): void {
  const scr = (cfg["screen"] ??= {}) as Record<string, unknown>;
  const fpW = asInt(scr["width"]);
  const fpH = asInt(scr["height"]);
  const fpAw = asInt(scr["avail_width"]);
  const fpAh = asInt(scr["avail_height"]);
  const insetW = fpW > 0 && fpAw > 0 ? Math.max(0, fpW - fpAw) : 0;
  let insetH = fpH > 0 && fpAh > 0 ? Math.max(0, fpH - fpAh) : 0;
  const claimsWindows = String((cfg["navigator"] as Record<string, unknown> | undefined)?.["platform"] ?? "")
    .toLowerCase()
    .startsWith("win");
  if (insetH === 0 && claimsWindows) insetH = windowsMinTaskbarHeight(cfg);
  const availW = Math.max(1, hw - insetW);
  const availH = Math.max(1, hh - insetH);

  scr["width"]        = hw;
  scr["height"]       = hh;
  scr["avail_width"]  = availW;
  scr["avail_height"] = availH;

  const win = (cfg["window"] ??= {}) as Record<string, unknown>;
  const outerH = Math.max(1, availH - DESKTOP_OUTER_HEIGHT_MARGIN);
  win["outer_width"]  = availW;
  win["outer_height"] = outerH;
  win["inner_width"]  = availW;
  win["inner_height"] = Math.max(1, outerH - 87);
}

/** Map `navigator.platform` → the launcher's default screen mode. A phone is "profile"
 *  whatever its platform says: an imported one can say plain "Linux". */
export function defaultScreenModeFor(platform: string, mobile = false): ScreenStrategy {
  if (mobile) return "profile";
  const os = normalizePlatform(platform);
  if (os === "macOS") return "cap_to_host";
  if (os === "Windows" || os === "Linux") return "use_host";
  return "profile";
}
