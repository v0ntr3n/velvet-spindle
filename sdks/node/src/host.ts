// Host machine introspection — logical CPU count, physical RAM and the
// primary monitor resolution. Mirrors `host_logical_cores`, `host_ram_gb`,
// `host_ram_bucket_gb` in `src-tauri/src/lib.rs`.
//
// All probes are best-effort: a thrown error returns `null` (or the
// documented fallback) instead of propagating.
import { cpus, platform as osPlatform, totalmem } from "node:os";
import { execFileSync, execSync } from "node:child_process";
import { readFileSync } from "node:fs";

/** Canonical host OS name (`"Windows" | "macOS" | "Linux" | ""`). */
export function hostOsName(): string {
  const plat = osPlatform();
  if (plat === "win32") return "Windows";
  if (plat === "darwin") return "macOS";
  if (plat === "linux") return "Linux";
  return "";
}

/** Logical CPU count (SMT threads). Falls back to 8 if `os.cpus()` is empty. */
export function hostLogicalCores(): number {
  try {
    const n = cpus().length;
    return n > 0 ? n : 8;
  } catch {
    return 8;
  }
}

/** Physical RAM in GiB, best-effort per OS. `null` on failure. */
export function hostRamGb(): number | null {
  try {
    const bytes = totalmem();
    if (Number.isFinite(bytes) && bytes > 0) {
      return Math.floor(bytes / (1024 ** 3));
    }
  } catch { /* fall back to OS probe */ }
  const plat = osPlatform();
  try {
    if (plat === "darwin") {
      const out = execFileSync("sysctl", ["-n", "hw.memsize"],
        { stdio: ["ignore", "pipe", "ignore"], timeout: 2000 }).toString().trim();
      const bytes = Number(out);
      if (!Number.isFinite(bytes) || bytes <= 0) return null;
      return Math.floor(bytes / (1024 ** 3));
    }
    if (plat === "linux") {
      const txt = readFileSync("/proc/meminfo", "utf8");
      for (const line of txt.split("\n")) {
        if (line.startsWith("MemTotal:")) {
          const kb = Number(line.split(/\s+/)[1]);
          if (!Number.isFinite(kb) || kb <= 0) return null;
          return Math.floor(kb / (1024 * 1024));
        }
      }
      return null;
    }
    if (plat === "win32") {
      const out = execSync(
        'powershell -NoProfile -Command "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory"',
        { stdio: ["ignore", "pipe", "ignore"], timeout: 4000 },
      ).toString().trim();
      const bytes = Number(out);
      if (!Number.isFinite(bytes) || bytes <= 0) return null;
      return Math.floor(bytes / (1024 ** 3));
    }
  } catch {
    return null;
  }
  return null;
}

/** Round host RAM to Chrome's deviceMemory bucket {8,16,32}; null → 16. */
export function hostRamBucketGb(): number {
  const gb = hostRamGb();
  if (gb === null) return 16;
  if (gb >= 32) return 32;
  if (gb >= 16) return 16;
  return 8;
}

// ---- Primary monitor (width, height) ----

export type Size = readonly [width: number, height: number];

const MAC_RES_RE = /Resolution:\s*(\d+)\s*x\s*(\d+)/g;
const XRANDR_CUR_RE = /^\s*(\d+)x(\d+)[^\n]*\*/m;

/** Primary monitor (width, height) in CSS pixels, or null on failure. */
export function hostScreenSize(): Size | null {
  const plat = osPlatform();
  try {
    if (plat === "darwin")  return macScreenSize();
    if (plat === "win32")   return windowsScreenSize();
    if (plat === "linux")   return linuxScreenSize();
  } catch {
    return null;
  }
  return null;
}

function macScreenSize(): Size | null {
  // `system_profiler SPDisplaysDataType` reports panel resolution, matching
  // what the launcher's primary_monitor() returns post-scale.
  let out: string;
  try {
    out = execFileSync("system_profiler", ["SPDisplaysDataType"],
      { stdio: ["ignore", "pipe", "ignore"], timeout: 4000 }).toString();
  } catch {
    return null;
  }
  let best: Size | null = null;
  for (const m of out.matchAll(MAC_RES_RE)) {
    const w = Number(m[1]); const h = Number(m[2]);
    if (!Number.isFinite(w) || !Number.isFinite(h)) continue;
    if (best === null || w * h > best[0] * best[1]) best = [w, h];
  }
  return best;
}

const WINDOWS_DPI_SCRIPT = [
  "$t = Add-Type -MemberDefinition '",
  '[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);',
  '[DllImport("shcore.dll")] public static extern int SetProcessDpiAwareness(int v);',
  '[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();',
  '[DllImport("user32.dll")] public static extern uint GetDpiForSystem();',
  '[DllImport("user32.dll")] public static extern int GetSystemMetrics(int n);',
  '[DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);',
  '[DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr h, IntPtr hdc);',
  '[DllImport("gdi32.dll")] public static extern int GetDeviceCaps(IntPtr hdc, int n);',
  "' -Name SxDpi -Namespace Sx -PassThru;",
  "try { if (-not $t::SetProcessDpiAwarenessContext([IntPtr](-4))) { try { [void]$t::SetProcessDpiAwareness(2) } catch { [void]$t::SetProcessDPIAware() } } } catch { try { [void]$t::SetProcessDpiAwareness(2) } catch { try { [void]$t::SetProcessDPIAware() } catch {} } };",
  "$dpi = 0;",
  "try { $dpi = [int]$t::GetDpiForSystem() } catch {};",
  "if ($dpi -le 0) { $hdc = $t::GetDC([IntPtr]::Zero); if ($hdc -ne [IntPtr]::Zero) { try { $dpi = $t::GetDeviceCaps($hdc, 88) } finally { [void]$t::ReleaseDC([IntPtr]::Zero, $hdc) } } };",
  "$w = $t::GetSystemMetrics(0); $h = $t::GetSystemMetrics(1);",
  'Write-Output "$w $h $dpi"',
].join(" ");

function windowsDisplayMetrics(): { width: number; height: number; scale: number } | null {
  try {
    const out = execFileSync("powershell", ["-NoProfile", "-Command", WINDOWS_DPI_SCRIPT], {
      stdio: ["ignore", "pipe", "ignore"],
      timeout: 8000,
    }).toString().trim();
    const parts = out.split(/\s+/);
    if (parts.length < 3) return null;
    const physW = Number(parts[0]);
    const physH = Number(parts[1]);
    const dpi = Number(parts[2]);
    const scale = roundScale(dpi / 96);
    if (scale === null || !Number.isFinite(physW) || !Number.isFinite(physH) || physW <= 0 || physH <= 0) {
      return null;
    }
    const width = Math.max(1, Math.round(physW / scale));
    const height = Math.max(1, Math.round(physH / scale));
    return { width, height, scale };
  } catch {
    return null;
  }
}

function windowsScreenSizeFallback(): Size | null {
  try {
    const out = execSync(
      'powershell -NoProfile -Command ' +
      '"Add-Type -AssemblyName System.Windows.Forms; ' +
      '$s=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; ' +
      '\\"$($s.Width)x$($s.Height)\\""',
      { stdio: ["ignore", "pipe", "ignore"], timeout: 4000 },
    ).toString().trim();
    const m = /^(\d+)x(\d+)$/.exec(out);
    if (m) {
      const w = Number(m[1]); const h = Number(m[2]);
      if (w > 0 && h > 0) return [w, h];
    }
  } catch {
    return null;
  }
  return null;
}

function windowsScreenSize(): Size | null {
  const m = windowsDisplayMetrics();
  if (m) return [m.width, m.height];
  return windowsScreenSizeFallback();
}

function linuxScreenSize(): Size | null {
  let out: string;
  try {
    out = execFileSync("xrandr", ["--query"],
      { stdio: ["ignore", "pipe", "ignore"], timeout: 4000 }).toString();
  } catch {
    return null;
  }
  const m = XRANDR_CUR_RE.exec(out);
  if (m) {
    const w = Number(m[1]); const h = Number(m[2]);
    if (w > 0 && h > 0) return [w, h];
  }
  return null;
}

const MAC_UI_RE = /UI Looks like:\s*(\d+)\s*x\s*(\d+)/g;
const XFT_DPI_RE = /^Xft\.dpi:\s*([0-9]+(?:\.[0-9]+)?)/m;

function roundScale(v: number): number | null {
  if (!Number.isFinite(v) || v <= 0 || v > 8) return null;
  return Math.round(v * 100) / 100;
}

/** Primary monitor scale factor (CSS DPR), best-effort per OS, or null on failure. */
export function hostScreenScale(): number | null {
  const plat = osPlatform();
  try {
    if (plat === "darwin") return macScreenScale();
    if (plat === "win32") return windowsScreenScale();
    if (plat === "linux") return linuxScreenScale();
  } catch {
    return null;
  }
  return null;
}

function macScreenScale(): number | null {
  let out: string;
  try {
    out = execFileSync("system_profiler", ["SPDisplaysDataType"],
      { stdio: ["ignore", "pipe", "ignore"], timeout: 4000 }).toString();
  } catch {
    return null;
  }
  const res = [...out.matchAll(MAC_RES_RE)];
  const ui = [...out.matchAll(MAC_UI_RE)];
  if (res.length > 0 && ui.length > 0) {
    const physW = Number(res[0][1]);
    const uiW = Number(ui[0][1]);
    if (physW > 0 && uiW > 0) return roundScale(physW / uiW);
  }
  if (/Retina/i.test(out)) return 2;
  if (res.length > 0) return 1;
  return null;
}

function windowsScreenScale(): number | null {
  const m = windowsDisplayMetrics();
  if (m) return m.scale;
  return windowsScreenSizeFallback() !== null ? 1 : null;
}

function linuxScreenScale(): number | null {
  for (const key of ["GDK_SCALE", "QT_SCALE_FACTOR"] as const) {
    const raw = process.env[key];
    if (raw) {
      const s = roundScale(Number(raw));
      if (s !== null) return s;
    }
  }
  try {
    const out = execFileSync("xrdb", ["-query"],
      { stdio: ["ignore", "pipe", "ignore"], timeout: 2000 }).toString();
    const m = XFT_DPI_RE.exec(out);
    if (m) {
      const s = roundScale(Number(m[1]) / 96);
      if (s !== null) return s;
    }
  } catch {
    // Fall back below if display size is readable.
  }
  return linuxScreenSize() !== null ? 1 : null;
}
