/// Shared automation control mode types, normalization, status classification,
/// and deterministic mock capability builder. Kept free of runtime imports so
/// `node --test` unit tests import it directly.

export const CONTROL_MODES = ["auto", "os_input", "motion_cdp"] as const;
export type ControlMode = (typeof CONTROL_MODES)[number];

/** Per-step override stored in block params: empty string inherits the default. */
export type StepControlMode = "" | ControlMode;

export type OsInputBackend = "win32" | "linux" | "unsupported" | (string & {});

/** Capabilities reported by `get_control_capabilities` / `GET /profiles/:id/control`. */
export type ControlCapabilities = {
  profile_id: string;
  running: boolean;
  pid: number | null;
  cdp_enabled: boolean;
  cdp_ws_url: string | null;
  bus_connected: boolean;
  bus_rpc_v2: boolean;
  os_input_available: boolean;
  os_input_backend: OsInputBackend;
  recommended_mode: ControlMode;
};

/** Compact visual state for a live profile's active control channel. */
export type ControlStatusKind = "zero_cdp" | "os_input" | "motion_cdp" | "offline";

const MODE_ALIASES: Record<string, ControlMode> = {
  auto: "auto",
  os_input: "os_input",
  "os-input": "os_input",
  osinput: "os_input",
  os: "os_input",
  win32: "os_input",
  linux: "os_input",
  motion_cdp: "motion_cdp",
  "motion-cdp": "motion_cdp",
  motioncdp: "motion_cdp",
  motion: "motion_cdp",
  cdp: "motion_cdp",
};

export function isControlMode(value: unknown): value is ControlMode {
  return typeof value === "string" && (CONTROL_MODES as readonly string[]).includes(value);
}

/** Normalizes a persisted or user-supplied control mode, matching Rust `ControlMode::from_str`. */
export function normalizeControlMode(value: unknown, fallback: ControlMode = "auto"): ControlMode {
  if (typeof value !== "string") return fallback;
  const key = value.trim().toLowerCase();
  return MODE_ALIASES[key] ?? fallback;
}

/** Normalizes a per-block `controlMode` param (`""` inherits the launcher default). */
export function normalizeStepControlMode(value: unknown): StepControlMode {
  if (typeof value !== "string") return "";
  const key = value.trim().toLowerCase();
  if (!key) return "";
  return MODE_ALIASES[key] ?? "";
}

/** Classifies a profile's runtime control capabilities for compact status badges. */
export function controlStatusKind(caps: ControlCapabilities | null | undefined): ControlStatusKind {
  if (!caps || !caps.running) return "offline";
  if (!caps.cdp_enabled && caps.os_input_available && caps.bus_rpc_v2) return "zero_cdp";
  if (caps.os_input_available && caps.recommended_mode === "os_input") return "os_input";
  if (caps.cdp_enabled) return "motion_cdp";
  return "offline";
}

export function osInputBackendForPlatform(hostPlatform: string): OsInputBackend {
  const lower = hostPlatform.trim().toLowerCase();
  if (lower.includes("win")) return "win32";
  if (lower.includes("linux")) return "linux";
  return "unsupported";
}

/** Builds deterministic control capabilities for the dev mock, matching `src-tauri/src/api.rs`. */
export function buildMockControlCapabilities({
  profileId,
  running,
  hostPlatform,
  isMobile = false,
}: {
  profileId: string;
  running?: { pid: number; cdp?: boolean } | null;
  hostPlatform: string;
  isMobile?: boolean;
}): ControlCapabilities {
  const backend = osInputBackendForPlatform(hostPlatform);
  const osAvailable = backend !== "unsupported";
  if (!running) {
    return {
      profile_id: profileId,
      running: false,
      pid: null,
      cdp_enabled: false,
      cdp_ws_url: null,
      bus_connected: false,
      bus_rpc_v2: false,
      os_input_available: osAvailable,
      os_input_backend: backend,
      recommended_mode: "motion_cdp",
    };
  }
  const cdpEnabled = !!running.cdp;
  const port = 9222 + (running.pid % 100);
  return {
    profile_id: profileId,
    running: true,
    pid: running.pid,
    cdp_enabled: cdpEnabled,
    cdp_ws_url: cdpEnabled ? `ws://127.0.0.1:${port}/devtools/browser/mock` : null,
    bus_connected: true,
    bus_rpc_v2: true,
    os_input_available: osAvailable,
    os_input_backend: backend,
    recommended_mode: osAvailable && !isMobile ? "os_input" : "motion_cdp",
  };
}
