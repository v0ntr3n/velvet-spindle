// node --test: real_gpu true -> false restoration (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { applyRealGpuBlocks } from "./realGpu.ts";

const amdTpl = {
  id: "win-amd-gcn5",
  payload: {
    webgl: { vendor: "Google Inc. (AMD)", renderer: "ANGLE (AMD, Radeon 0x1638)" },
    webgpu: { vendor: "amd", architecture: "gcn-5", subgroupMinSize: 64, subgroupMaxSize: 64 },
  },
};

const fallbackTpl = {
  id: "win-amd-rdna3",
  payload: {
    webgl: { vendor: "Google Inc. (AMD)", renderer: "ANGLE (AMD, Radeon 840M)" },
    webgpu: { vendor: "amd", architecture: "rdna-3", subgroupMinSize: 32, subgroupMaxSize: 64 },
  },
};

test("real_gpu: true strips webgl and webgpu", () => {
  const base: Record<string, any> = {
    _meta: { gpu_preset_id: "win-amd-gcn5", real_gpu: true },
    webgl: { renderer: "R" },
    webgpu: { vendor: "amd" },
  };
  applyRealGpuBlocks(base, { realGpu: true, keep: true, prev: base, lib: amdTpl });
  assert.equal(base.webgl, undefined);
  assert.equal(base.webgpu, undefined);
});

test("real_gpu: true -> false restores webgl and webgpu from lib template without mutating lib", () => {
  const prev = { _meta: { gpu_preset_id: "win-amd-gcn5", real_gpu: true }, name: "Profile 1" };
  const base: Record<string, any> = { _meta: { gpu_preset_id: "win-amd-gcn5" }, name: "Profile 1" };
  applyRealGpuBlocks(base, { realGpu: false, keep: true, prev, lib: amdTpl });
  assert.deepEqual(base.webgl, amdTpl.payload.webgl);
  assert.deepEqual(base.webgpu, amdTpl.payload.webgpu);
  assert.notEqual(base.webgl, amdTpl.payload.webgl, "must deep clone");
  assert.equal(base._meta.gpu_preset_id, "win-amd-gcn5");
});

test("real_gpu: true -> false falls back to compatible host template when gpu_preset_id is absent", () => {
  const prev = { _meta: { gpu_preset_id: "", real_gpu: true }, name: "Legacy" };
  const base: Record<string, any> = { _meta: { gpu_preset_id: "" }, name: "Legacy" };
  applyRealGpuBlocks(base, { realGpu: false, keep: true, prev, lib: null, fallback: fallbackTpl });
  assert.deepEqual(base.webgl, fallbackTpl.payload.webgl);
  assert.deepEqual(base.webgpu, fallbackTpl.payload.webgpu);
  assert.equal(base._meta.gpu_preset_id, "win-amd-rdna3");
});

test("already-broken hybrid stored profile (real_gpu unset, webgl/webgpu both absent) is also repaired", () => {
  const prev = { _meta: { gpu_preset_id: "win-amd-gcn5" }, name: "Hybrid" };
  const base: Record<string, any> = { _meta: { gpu_preset_id: "win-amd-gcn5" }, name: "Hybrid" };
  applyRealGpuBlocks(base, { realGpu: false, keep: true, prev, lib: amdTpl });
  assert.deepEqual(base.webgl, amdTpl.payload.webgl);
  assert.deepEqual(base.webgpu, amdTpl.payload.webgpu);
});

test("non-real_gpu Linux profile (has webgl, no webgpu) is left untouched", () => {
  const prev = {
    _meta: { gpu_preset_id: "linux-gt1030" },
    webgl: { renderer: "ANGLE (NVIDIA, GT 1030, OpenGL 4.6)" },
  };
  const base: Record<string, any> = JSON.parse(JSON.stringify(prev));
  applyRealGpuBlocks(base, { realGpu: false, keep: true, prev, lib: amdTpl });
  assert.deepEqual(base.webgl, prev.webgl);
  assert.equal(base.webgpu, undefined);
});
