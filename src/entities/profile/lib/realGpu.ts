/// Real-GPU passthrough transitions for stored profile payloads.
/// Zero runtime imports so `npm run test:unit` runs it directly.

type GpuPayload = {
  webgl?: unknown;
  webgpu?: unknown;
};

type GpuTemplateLike = {
  id: string;
  payload?: GpuPayload | null;
};

/**
 * Applies the `real_gpu` flag onto a cloned stored profile object `base`:
 * - When `realGpu` is true: deletes `base.webgl` and `base.webgpu` so the
 *   browser reports this computer's real GPU natively.
 * - When `realGpu` transitions `true -> false` (or `base` kept a prior stored
 *   profile that had both `webgl` and `webgpu` stripped): restores `webgl` and
 *   `webgpu` from `lib` (falling back to `fallback` when `lib` is absent), so
 *   the profile never saves in a broken hybrid state with `real_gpu` unset and
 *   GPU blocks still missing.
 */
export function applyRealGpuBlocks(
  base: Record<string, any>,
  opts: {
    realGpu: boolean;
    keep: boolean;
    prev?: Record<string, any> | null;
    lib: GpuTemplateLike | null;
    fallback?: GpuTemplateLike | null;
  },
): void {
  if (opts.realGpu) {
    delete base.webgl;
    delete base.webgpu;
    return;
  }
  const restoringFromRealGpu =
    opts.prev?._meta?.real_gpu === true || (opts.keep && base.webgl == null && base.webgpu == null);
  if (!restoringFromRealGpu) return;

  const entry = opts.lib ?? opts.fallback ?? null;
  const source = entry?.payload;
  if (!source) return;

  let restored = false;
  if (base.webgl == null && source.webgl != null) {
    base.webgl = JSON.parse(JSON.stringify(source.webgl));
    restored = true;
  }
  if (base.webgpu == null && source.webgpu != null) {
    base.webgpu = JSON.parse(JSON.stringify(source.webgpu));
    restored = true;
  }
  if (restored && !opts.lib && entry && base._meta && typeof base._meta === "object") {
    base._meta.gpu_preset_id = entry.id;
  }
}
