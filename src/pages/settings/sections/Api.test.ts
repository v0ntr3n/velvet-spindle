// node --test: Settings API section opt-in default fallback (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = fileURLToPath(new URL(".", import.meta.url));
const src = readFileSync(join(HERE, "Api.tsx"), "utf8");

test("ApiSection defaults api_enabled to false when omitted in saved or draft settings", () => {
  assert.match(src, /saved\.api_enabled\s*\?\?\s*false/);
  assert.match(src, /s\.api_enabled\s*\?\?\s*false/);
  assert.doesNotMatch(src, /api_enabled\s*\?\?\s*true/);
});
