// node --test: IncompatibleExplainer reason classification (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { classifyCompatIssues } from "./reasons.ts";
import type { GpuCompat } from "../../../entities/fingerprint/model/types.ts";

const base = (overrides: Partial<GpuCompat> = {}): GpuCompat => ({
  compatible: false,
  missing_webgl1: [],
  missing_webgl2: [],
  missing_webgpu: [],
  profile_renderer: "ANGLE (NVIDIA, Quadro P4000)",
  ...overrides,
});

test("subgroup_mismatch alone classifies as subgroup_mismatch without WebGL extension claims", () => {
  const res = classifyCompatIssues(base({ subgroup_mismatch: true, vendor_mismatch: true }));
  assert.equal(res.intro, "subgroup_mismatch");
  assert.deepEqual(res.uniqueWebgl, []);
  assert.deepEqual(res.uniqueWebgpu, []);
  assert.equal(res.showSubgroupMismatch, true);
  assert.equal(res.showVendorMismatch, true);
  assert.equal(res.showSoftwareHost, false);
});

test("software_host alone classifies as software_host", () => {
  const res = classifyCompatIssues(base({ software_host: true }));
  assert.equal(res.intro, "software_host");
  assert.equal(res.showSoftwareHost, true);
  assert.equal(res.showSubgroupMismatch, false);
  assert.equal(res.showVendorMismatch, false);
});

test("vendor_mismatch alone classifies as vendor_mismatch", () => {
  const res = classifyCompatIssues(base({ compatible: true, vendor_mismatch: true }));
  assert.equal(res.intro, "vendor_mismatch");
  assert.equal(res.showVendorMismatch, true);
});

test("missing WebGL and WebGPU deduplicate and preserve subgroup/vendor flags", () => {
  const res = classifyCompatIssues(
    base({
      missing_webgl1: ["EXT_a", "EXT_b"],
      missing_webgl2: ["EXT_b", "EXT_c"],
      missing_webgpu: ["shader-f16", "shader-f16"],
      subgroup_mismatch: true,
      vendor_mismatch: true,
    }),
  );
  assert.equal(res.intro, "both");
  assert.deepEqual(res.uniqueWebgl, ["EXT_a", "EXT_b", "EXT_c"]);
  assert.deepEqual(res.uniqueWebgpu, ["shader-f16"]);
  assert.equal(res.showSubgroupMismatch, true);
  assert.equal(res.showVendorMismatch, true);

  assert.equal(classifyCompatIssues(base({ missing_webgl1: ["EXT_a"] })).intro, "webgl");
  assert.equal(classifyCompatIssues(base({ missing_webgpu: ["subgroups"] })).intro, "webgpu");
});
