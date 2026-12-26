// node --test: 4-tier GPU compatibility ranking (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { selectCompatTier } from "./gpuCompatTier.ts";
import type { GpuCompat } from "../../entities/fingerprint/model/types.ts";

const mk = (
  compatible: boolean,
  subgroup_mismatch = false,
  vendor_mismatch = false,
): GpuCompat => ({
  compatible,
  missing_webgl1: [],
  missing_webgl2: [],
  missing_webgpu: [],
  subgroup_mismatch,
  vendor_mismatch,
  profile_renderer: "",
});

const ids = (xs: readonly { id: string }[]) => xs.map((x) => x.id);

test("selectCompatTier walks all four tiers matching backend select_compat_tier", () => {
  const candidates = [
    { id: "t1-amd-gcn" },
    { id: "t1-amd-rdna" },
    { id: "t2-intel-cross" },
    { id: "t3-sub-flag" },
    { id: "t4-nv-wave32" },
    { id: "t4-hd5300-zero" },
  ];
  const verdicts: Record<string, GpuCompat> = {
    "t1-amd-gcn": mk(true, false, false),
    "t1-amd-rdna": mk(true, false, false),
    "t2-intel-cross": mk(true, false, true),
    "t3-sub-flag": mk(true, true, true),
    "t4-nv-wave32": mk(false, true, true),
    "t4-hd5300-zero": mk(false, true, true),
  };

  // Tier 1: compatible && !subgroup_mismatch && !vendor_mismatch
  assert.deepEqual(ids(selectCompatTier(candidates, verdicts)), ["t1-amd-gcn", "t1-amd-rdna"]);
  // Tier 2: compatible && !subgroup_mismatch (cross-vendor fallback)
  assert.deepEqual(ids(selectCompatTier(candidates.slice(2), verdicts)), ["t2-intel-cross"]);
  // Tier 3: compatible
  assert.deepEqual(ids(selectCompatTier(candidates.slice(3), verdicts)), ["t3-sub-flag"]);
  // Tier 4: all candidates when none are compatible
  assert.deepEqual(ids(selectCompatTier(candidates.slice(4), verdicts)), ["t4-nv-wave32", "t4-hd5300-zero"]);
});

test("selectCompatTier handles empty verdicts and partially verified lists", () => {
  const candidates = [{ id: "a" }, { id: "b" }];
  assert.deepEqual(ids(selectCompatTier(candidates, {})), ["a", "b"]);
  assert.deepEqual(ids(selectCompatTier([], {})), []);

  // Verified compatible beats unverified; unverified beats known-incompatible.
  assert.deepEqual(ids(selectCompatTier(candidates, { a: mk(true, false, false) })), ["a"]);
  assert.deepEqual(ids(selectCompatTier(candidates, { a: mk(false, true, true) })), ["b"]);
});
