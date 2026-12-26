// node --test: profile form desktop window height margin and media_devices_custom (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// Resolve Vite-style extensionless `.ts` / directory `/index.ts` imports and stub
// the React/JSON `shared/i18n` barrel (unused by `form.ts`, imported via `utils.ts`).
registerHooks({
  resolve(specifier: string, context: { parentURL?: string }, nextResolve: (specifier: string, context: unknown) => unknown) {
    if (specifier === "../i18n" && context.parentURL?.endsWith("/shared/lib/utils.ts")) {
      return { url: "data:text/javascript,export const appLocale = () => 'en-US';", shortCircuit: true };
    }
    if (specifier.startsWith(".") && context.parentURL?.startsWith("file:")) {
      const base = resolve(dirname(fileURLToPath(context.parentURL)), specifier);
      if (existsSync(`${base}.ts`)) {
        return { url: pathToFileURL(`${base}.ts`).href, shortCircuit: true };
      }
      if (existsSync(resolve(base, "index.ts"))) {
        return { url: pathToFileURL(resolve(base, "index.ts")).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const { defaultForm, fromStored, toStored } = await import("./form.ts");
import type { FingerprintEntry } from "../../fingerprint/model/types.ts";

const makeLib = (overrides: Record<string, unknown> = {}): FingerprintEntry => ({
  id: "win-rx7800xt",
  label: "RX 7800 XT",
  platform: "Windows",
  chrome: "159",
  gpu: "AMD Radeon RX 7800 XT",
  tag_color: "#000000",
  builtin: true,
  payload: {
    navigator: {
      platform: "Win32",
      user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
      language: "en-US",
      hardware_concurrency: 12,
      device_memory: 8,
    },
    screen: {
      width: 1920,
      height: 1080,
      avail_width: 1920,
      avail_height: 1032,
      device_pixel_ratio: 1,
    },
    media_devices: {
      audio_input_count: 1,
      audio_output_count: 1,
      video_input_count: 0,
    },
    ...overrides,
  },
});

test("toStored derives DPR-safe desktop outer_height = availH - 4 for host/custom screens", () => {
  const lib = makeLib();
  // Host screen 1536x864 with 48px Win11 taskbar inset from template -> availH = 816 -> outer_height = 812.
  const f = {
    ...fromStored({ ...lib.payload, _meta: { gpu_preset_id: lib.id } }),
    screen_host: true,
    screen_w: 1536,
    screen_h: 864,
    screen_dpr: 1.25,
  };
  const stored = toStored(f, lib);
  assert.equal(stored.screen.avail_height, 816);
  assert.equal(stored.window.outer_height, 812);
  assert.equal(stored.window.inner_height, 812 - 87);

  // Custom screen with 105px macOS-style inset -> availH = 759 -> outer_height = 755.
  const macLib = makeLib({
    screen: { width: 1710, height: 1112, avail_width: 1710, avail_height: 1007, device_pixel_ratio: 2 },
  });
  const fCustom = {
    ...fromStored({ ...macLib.payload, _meta: { gpu_preset_id: macLib.id } }),
    screen_custom: true,
    screen_w: 1536,
    screen_h: 864,
  };
  const storedCustom = toStored(fCustom, macLib);
  assert.equal(storedCustom.screen.avail_height, 759);
  assert.equal(storedCustom.window.outer_height, 755);
  assert.equal(storedCustom.window.inner_height, 755 - 87);
});

test("toStored derives outer_height = availH - 4 in keep_focus/maximized fallback without window block", () => {
  const lib = makeLib({
    screen: { width: 1536, height: 864, avail_width: 1536, avail_height: 816, device_pixel_ratio: 1.25 },
  });
  const f = {
    ...fromStored({ ...lib.payload, _meta: { gpu_preset_id: lib.id } }),
    screen_w: 0,
    screen_h: 0,
    keep_focus: true,
  };
  const stored = toStored(f, lib);
  assert.equal(stored.window.keep_focus, true);
  assert.equal(stored.window.outer_height, 812);
  assert.equal(stored.window.inner_height, 812 - 87);
});

test("toStored marks _meta.media_devices_custom only when counts differ from baseline or were already custom", () => {
  const lib = makeLib();

  // Untouched new profile from template ({1,1,0}): no media_devices_custom flag.
  const untouched = fromStored({ ...lib.payload, _meta: { gpu_preset_id: lib.id } });
  const savedUntouched = toStored(untouched, lib);
  assert.equal(savedUntouched._meta.media_devices_custom, undefined);
  assert.deepEqual(savedUntouched.media_devices, {
    audio_input_count: 1,
    audio_output_count: 1,
    video_input_count: 0,
  });

  // New profile where user edited webcam 0 -> 2: sets _meta.media_devices_custom = true.
  const editedNew = { ...untouched, media_video_in: 2 };
  const savedEditedNew = toStored(editedNew, lib);
  assert.equal(savedEditedNew._meta.media_devices_custom, true);
  assert.equal(savedEditedNew.media_devices.video_input_count, 2);

  // Editing unrelated fields on existing non-custom profile keeps media_devices_custom absent.
  const reEditedName = toStored({ ...fromStored(savedUntouched), name: "Renamed" }, lib, savedUntouched);
  assert.equal(reEditedName._meta.media_devices_custom, undefined);

  // Editing media count on existing non-custom profile marks media_devices_custom = true.
  const editedExisting = toStored(
    { ...fromStored(savedUntouched), media_audio_in: 2 },
    lib,
    savedUntouched,
  );
  assert.equal(editedExisting._meta.media_devices_custom, true);
  assert.equal(editedExisting.media_devices.audio_input_count, 2);

  // Subsequent non-media edit on an already-custom profile preserves media_devices_custom = true.
  const preservedCustom = toStored(
    { ...fromStored(editedExisting), notes: "keep custom" },
    lib,
    editedExisting,
  );
  assert.equal(preservedCustom._meta.media_devices_custom, true);

  // Null template fallback: defaultForm (1,1,1) is not custom; changed counts are custom.
  assert.equal(toStored(defaultForm(), null)._meta.media_devices_custom, undefined);
  assert.equal(toStored({ ...defaultForm(), media_video_in: 0 }, null)._meta.media_devices_custom, true);
});
