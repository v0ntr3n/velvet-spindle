import { expect, test, type Page } from "@playwright/test";
import { openApp } from "./support/app";

type Internals = { invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> };
type Mock = {
  state: {
    settings: Record<string, unknown>;
    automation: { id: string; blocks: { id: string; kind: string; params: Record<string, unknown> }[] }[];
  };
  calls: Record<string, number>;
};

const invoke = (page: Page, cmd: string, args: Record<string, unknown> = {}) =>
  page.evaluate(
    ([c, a]) => (window as unknown as { __TAURI_INTERNALS__: Internals }).__TAURI_INTERNALS__.invoke(c as string, a as Record<string, unknown>),
    [cmd, args] as const,
  );
const storedSetting = (page: Page, key: string) =>
  page.evaluate((k) => (window as unknown as { __shardxMock: Mock }).__shardxMock.state.settings[k], key);

test("Settings > API & MCP: Default control mode persists via Save and reverts on Don't save", async ({ page }) => {
  await openApp(page, { section: "settings" });
  await page.getByRole("tab", { name: "API & MCP" }).click();

  const row = page.locator("[data-setting='control-mode']");
  await expect(row).toBeVisible();
  const select = row.getByRole("combobox", { name: "Default control mode" });
  await expect(select).toContainText("Auto");
  await expect(select).toContainText("Recommended");

  // Single-line help & CRAFT-31 width check.
  const helpBox = (await row.locator("[data-setting-help]").boundingBox())!;
  expect(helpBox.height).toBeLessThanOrEqual(19);
  const selectBox = (await select.boundingBox())!;
  expect(selectBox.width).toBeLessThanOrEqual(240);

  // Changing opens the Save bar without writing immediately.
  await select.click();
  await page.getByRole("option", { name: "Native OS input (zero-CDP)" }).click();
  const bar = page.locator("[data-save-bar]");
  await expect(bar).toBeVisible();
  expect(await storedSetting(page, "default_control_mode")).toBe("auto");

  // Save persists and survives reload.
  await bar.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator("[data-toast]").getByText("Settings saved", { exact: true })).toBeVisible();
  await expect.poll(() => storedSetting(page, "default_control_mode")).toBe("os_input");

  await page.reload();
  await page.getByRole("tab", { name: "API & MCP" }).click();
  await expect(row.getByRole("combobox", { name: "Default control mode" })).toContainText("Native OS input (zero-CDP)");

  // Switching and clicking Don't save reverts to saved choice.
  await row.getByRole("combobox", { name: "Default control mode" }).click();
  await page.getByRole("option", { name: "Stealth motion (CDP)" }).click();
  await bar.getByRole("button", { name: "Don’t save" }).click();
  await expect(bar).toHaveCount(0);
  await expect(row.getByRole("combobox", { name: "Default control mode" })).toContainText("Native OS input (zero-CDP)");
  expect(await storedSetting(page, "default_control_mode")).toBe("os_input");
});

test("Automation editor: interactive blocks expose per-step Control mode override without panel overflow", async ({ page }) => {
  await openApp(page, { section: "automation" });
  await page.getByText("Pricing scrape 6h", { exact: true }).click();
  await expect(page.getByRole("button", { name: "Add step" })).toBeVisible();

  // Add a Click block from the library so StepDetails opens on it.
  await page.getByRole("button", { name: "Add step" }).click();
  const picker = page.getByRole("dialog");
  await picker.getByRole("button", { name: "Pointer" }).click();
  await picker.getByRole("option", { name: /^Click\b/ }).click();

  const panel = page.locator("[data-editor-panel]");
  const modeSelect = panel.getByRole("combobox", { name: "Control mode" });
  await expect(modeSelect).toBeVisible();
  await expect(modeSelect).toContainText("Use default");

  await modeSelect.click();
  await page.getByRole("option", { name: "Native OS input (zero-CDP)" }).click();
  await expect(modeSelect).toContainText("Native OS input (zero-CDP)");

  // Panel must never scroll horizontally.
  expect(await panel.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0);

  // Save persists params.controlMode on the step.
  await page.locator("[data-editor-save]").getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() =>
    page.evaluate(() => {
      const proj = (window as unknown as { __shardxMock: Mock }).__shardxMock.state.automation.find((p) => p.id === "proj-pricing");
      return proj?.blocks.find((b) => b.kind === "click")?.params.controlMode ?? null;
    }),
  ).toBe("os_input");
});

test("Live control capability badge appears in running Profile Peek and Automation browser panel, and mock IPC responds", async ({ page }) => {
  await openApp(page);

  // Running profile ("Amazon US seller") displays live control badge in Peek's Activity section.
  await page.locator("[role='row'][data-profile-id]", { hasText: "Amazon US seller" }).locator("[data-cell='name']").click();
  const peek = page.locator("aside[data-peek='profile']");
  await expect(peek).toBeVisible();
  const badge = peek.locator("[data-peek-activity] [data-control-status]");
  await expect(badge).toBeVisible();
  await expect(badge).toHaveAttribute("data-control-status", "zero_cdp");
  await expect(badge).toContainText("Zero-CDP");

  // Stopped profile ("Sandbox") hides the live control badge.
  await page.locator("[role='row'][data-profile-id]", { hasText: "Sandbox" }).locator("[data-cell='name']").click();
  await expect(peek.locator("[data-peek-activity] [data-control-status]")).toHaveCount(0);

  // Direct mock IPC verification for get_control_capabilities & bus_rpc_call.
  const caps = (await invoke(page, "get_control_capabilities", { profileId: "a78a0eea" })) as Record<string, unknown>;
  expect(caps.profile_id).toBe("a78a0eea");
  expect(caps.running).toBe(true);
  expect(caps.cdp_enabled).toBe(false);
  expect(caps.bus_connected).toBe(true);
  expect(caps.bus_rpc_v2).toBe(true);

  const rect = (await invoke(page, "bus_rpc_call", { profileId: "a78a0eea", method: "dom.rect", params: { selector: "button" } })) as Record<string, unknown>;
  expect(rect.visible).toBe(true);
  expect(typeof rect.x).toBe("number");

  // Stopped profile rejects bus_rpc_call cleanly.
  const err = await page.evaluate(async () => {
    try {
      await (window as unknown as { __TAURI_INTERNALS__: Internals }).__TAURI_INTERNALS__.invoke("bus_rpc_call", {
        profileId: "f62a9d43",
        method: "page.info",
      });
      return null;
    } catch (e) {
      return String(e);
    }
  });
  expect(err).toContain("not running");

  // Automation browser column shows live control channel when a profile is started there.
  await openApp(page, { section: "automation" });
  await page.getByText("Pricing scrape 6h", { exact: true }).click();
  await page.getByRole("button", { name: "Open browser" }).click();
  const column = page.locator("[data-browser-column]");
  await expect(column).toBeVisible();
  await column.getByRole("combobox", { name: "Choose a profile…" }).click();
  await page.getByRole("option", { name: "Scraper pricing" }).click();
  await column.getByRole("button", { name: "Start", exact: true }).click();
  await expect(column.locator("[data-browser-control] [data-control-status]")).toBeVisible({ timeout: 5_000 });
});
