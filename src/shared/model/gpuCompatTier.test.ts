// node --test: 5-tier GPU compatibility ranking (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { selectCompatTier } from "./gpuCompatTier.ts";
import type { GpuCompat } from "../../entities/fingerprint/model/types.ts";

const mk = (
  compatible: boolean,
  subgroup_mismatch = false,
  vendor_mismatch = false,
  arch_exact?: boolean,
): GpuCompat => ({
  compatible,
  missing_webgl1: [],
  missing_webgl2: [],
  missing_webgpu: [],
  subgroup_mismatch,
  vendor_mismatch,
  ...(arch_exact !== undefined ? { arch_exact } : {}),
  profile_renderer: "",
});

const ids = (xs: readonly { id: string }[]) => xs.map((x) => x.id);

test("selectCompatTier walks all five tiers matching backend select_compat_tier", () => {
  const candidates = [
    { id: "t0-amd-gcn5" },
    { id: "t1-amd-rdna3" },
    { id: "t1-amd-rdna2-legacy" },
    { id: "t2-intel-cross" },
    { id: "t3-sub-flag" },
    { id: "t4-nv-wave32" },
    { id: "t4-hd5300-zero" },
  ];
  const verdicts: Record<string, GpuCompat> = {
    "t0-amd-gcn5": mk(true, false, false, true),
    "t1-amd-rdna3": mk(true, false, false, false),
    "t1-amd-rdna2-legacy": mk(true, false, false),
    "t2-intel-cross": mk(true, false, true, true),
    "t3-sub-flag": mk(true, true, false, true),
    "t4-nv-wave32": mk(false, false, false, true),
    "t4-hd5300-zero": mk(false, true, true, false),
  };

  // Tier 0: compatible && !subgroup_mismatch && !vendor_mismatch && arch_exact
  assert.deepEqual(ids(selectCompatTier(candidates, verdicts)), ["t0-amd-gcn5"]);
  // Tier 1: compatible && !subgroup_mismatch && !vendor_mismatch (arch_exact false or omitted)
  assert.deepEqual(ids(selectCompatTier(candidates.slice(1), verdicts)), ["t1-amd-rdna3", "t1-amd-rdna2-legacy"]);
  // Tier 2: compatible && !subgroup_mismatch (cross-vendor fallback; arch_exact does not bypass vendor_mismatch)
  assert.deepEqual(ids(selectCompatTier(candidates.slice(3), verdicts)), ["t2-intel-cross"]);
  // Tier 3: compatible (arch_exact does not bypass subgroup_mismatch)
  assert.deepEqual(ids(selectCompatTier(candidates.slice(4), verdicts)), ["t3-sub-flag"]);
  // Tier 4: all candidates when none are compatible (arch_exact does not bypass compatible=false)
  assert.deepEqual(ids(selectCompatTier(candidates.slice(5), verdicts)), ["t4-nv-wave32", "t4-hd5300-zero"]);
});

test("selectCompatTier falls through cleanly when arch_exact is absent", () => {
  const candidates = [{ id: "amd-a" }, { id: "amd-b" }, { id: "intel-c" }];
  const verdicts: Record<string, GpuCompat> = {
    "amd-a": mk(true, false, false),
    "amd-b": mk(true, false, false),
    "intel-c": mk(true, false, true),
  };
  assert.deepEqual(ids(selectCompatTier(candidates, verdicts)), ["amd-a", "amd-b"]);
});

test("selectCompatTier handles empty verdicts and partially verified lists", () => {
  const candidates = [{ id: "a" }, { id: "b" }];
  assert.deepEqual(ids(selectCompatTier(candidates, {})), ["a", "b"]);
  assert.deepEqual(ids(selectCompatTier([], {})), []);

  // Verified compatible beats unverified; unverified beats known-incompatible.
  assert.deepEqual(ids(selectCompatTier(candidates, { a: mk(true, false, false) })), ["a"]);
  assert.deepEqual(ids(selectCompatTier(candidates, { a: mk(false, true, true) })), ["b"]);
});
