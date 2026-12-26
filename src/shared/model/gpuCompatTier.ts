/// 5-tier GPU compatibility candidate selector mirroring backend
/// `select_compat_tier` (src-tauri/src/api.rs).
/// Zero runtime imports so `npm run test:unit` runs it directly.

import type { GpuCompat } from "../../entities/fingerprint/model/types";

/**
 * Selects the highest-priority non-empty compatibility tier from `candidates`:
 * - Tier 0: `compatible && !subgroup_mismatch && !vendor_mismatch && Boolean(arch_exact)`
 * - Tier 1: `compatible && !subgroup_mismatch && !vendor_mismatch`
 * - Tier 2: `compatible && !subgroup_mismatch`
 * - Tier 3: `compatible`
 * - Unverified fallback: `verdicts[id]?.compatible !== false` (when all known verdicts are false)
 * - Tier 4: all candidates (never empty when `candidates` is non-empty)
 *
 * When `verdicts` has no entry for any candidate (probe unavailable or timed
 * out with an empty map), returns all candidates unchanged (Tier 4).
 */
export function selectCompatTier<T extends { id: string }>(
  candidates: readonly T[],
  verdicts: Readonly<Record<string, GpuCompat | undefined>>,
): T[] {
  if (candidates.length === 0) return [];
  const hasAnyVerdict = candidates.some((c) => verdicts[c.id] !== undefined);
  if (!hasAnyVerdict) return [...candidates];

  const isCompatible = (c: T) => verdicts[c.id]?.compatible === true;
  const noSubgroup = (c: T) => verdicts[c.id]?.subgroup_mismatch !== true;
  const noVendor = (c: T) => verdicts[c.id]?.vendor_mismatch !== true;
  const isArchExact = (c: T) => Boolean(verdicts[c.id]?.arch_exact);

  const t0 = candidates.filter((c) => isCompatible(c) && noSubgroup(c) && noVendor(c) && isArchExact(c));
  if (t0.length > 0) return t0;

  const t1 = candidates.filter((c) => isCompatible(c) && noSubgroup(c) && noVendor(c));
  if (t1.length > 0) return t1;

  const t2 = candidates.filter((c) => isCompatible(c) && noSubgroup(c));
  if (t2.length > 0) return t2;

  const t3 = candidates.filter((c) => isCompatible(c));
  if (t3.length > 0) return t3;

  const unverified = candidates.filter((c) => verdicts[c.id]?.compatible !== false);
  if (unverified.length > 0) return unverified;

  return [...candidates];
}
