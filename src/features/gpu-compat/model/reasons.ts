/// Pure reason classifier for IncompatibleExplainer so UI rendering and unit
/// tests share the exact same priority and visibility logic.
/// Zero runtime imports so `npm run test:unit` runs it directly.

import type { GpuCompat } from "../../../entities/fingerprint/model/types";

export type IncompatibleIntroKind =
  | "both"
  | "webgl"
  | "webgpu"
  | "software_host"
  | "subgroup_mismatch"
  | "vendor_mismatch";

export type IncompatibleBreakdown = {
  intro: IncompatibleIntroKind;
  uniqueWebgl: string[];
  uniqueWebgpu: string[];
  showSoftwareHost: boolean;
  showSubgroupMismatch: boolean;
  showVendorMismatch: boolean;
};

export function classifyCompatIssues(compat: GpuCompat): IncompatibleBreakdown {
  const uniqueWebgl = Array.from(
    new Set([...(compat.missing_webgl1 ?? []), ...(compat.missing_webgl2 ?? [])]),
  );
  const uniqueWebgpu = Array.from(new Set(compat.missing_webgpu ?? []));
  const showSoftwareHost = compat.software_host === true;
  const showSubgroupMismatch = compat.subgroup_mismatch === true;
  const showVendorMismatch = compat.vendor_mismatch === true;

  let intro: IncompatibleIntroKind;
  if (uniqueWebgl.length > 0 && uniqueWebgpu.length > 0) {
    intro = "both";
  } else if (uniqueWebgl.length > 0) {
    intro = "webgl";
  } else if (uniqueWebgpu.length > 0) {
    intro = "webgpu";
  } else if (showSoftwareHost) {
    intro = "software_host";
  } else if (showSubgroupMismatch) {
    intro = "subgroup_mismatch";
  } else {
    intro = "vendor_mismatch";
  }

  return {
    intro,
    uniqueWebgl,
    uniqueWebgpu,
    showSoftwareHost,
    showSubgroupMismatch,
    showVendorMismatch,
  };
}
