#!/usr/bin/env node
// Strict CLI validator for ShardX fingerprint templates.
// Usage: node scripts/validate-fingerprints.mjs [--dir fingerprints] [--json] [--strict-corpus] [--no-corpus]
// Exits 0 only when zero validation errors exist; exits 1 on ANY error.

import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { validateDirectory } from "./fingerprint-schema.mjs";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const DEFAULT_DIR = resolve(ROOT, "fingerprints");

export function parseArgs(argv) {
  const opts = {
    dir: DEFAULT_DIR,
    json: false,
    allowEmpty: false,
    skipCorpus: false,
    strictCorpus: false,
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--dir") {
      const next = argv[++i];
      if (!next) throw new Error("--dir requires a path argument");
      opts.dir = resolve(process.cwd(), next);
    } else if (arg.startsWith("--dir=")) {
      const val = arg.slice("--dir=".length);
      if (!val) throw new Error("--dir= requires a path argument");
      opts.dir = resolve(process.cwd(), val);
    } else if (arg === "--json") {
      opts.json = true;
    } else if (arg === "--allow-empty") {
      opts.allowEmpty = true;
    } else if (arg === "--no-corpus") {
      opts.skipCorpus = true;
    } else if (arg === "--strict-corpus") {
      opts.strictCorpus = true;
    } else if (arg === "-h" || arg === "--help") {
      opts.help = true;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

export function formatTextReport(report) {
  const lines = [];
  const allErrors = [...report.errors, ...report.corpusErrors];
  const allWarnings = [...report.warnings, ...report.corpusWarnings];

  if (allErrors.length > 0) {
    for (const issue of allErrors) {
      const loc = issue.path ? `${issue.file} (${issue.path})` : issue.file;
      lines.push(`ERROR  ${loc}  [${issue.rule}] ${issue.message}`);
    }
  }
  if (allWarnings.length > 0) {
    for (const issue of allWarnings) {
      const loc = issue.path ? `${issue.file} (${issue.path})` : issue.file;
      lines.push(`WARN   ${loc}  [${issue.rule}] ${issue.message}`);
    }
  }

  const p = report.byPlatform;
  const breakdown = `Windows=${p.Windows} macOS=${p.macOS} Linux=${p.Linux} Android=${p.Android}` +
    (p.unknown ? ` unknown=${p.unknown}` : "");
  const status = report.ok ? "PASS" : "FAIL";
  lines.push(
    `fingerprints ${status}: ${report.passed}/${report.total} valid (${breakdown}) — ${report.errorCount} error(s), ${report.warningCount} warning(s)`,
  );
  return lines.join("\n");
}

export function runCli(argv = process.argv.slice(2), io = { out: console.log, err: console.error }) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (e) {
    io.err(`validate-fingerprints: ${e.message}`);
    return 2;
  }

  if (opts.help) {
    io.out("Usage: node scripts/validate-fingerprints.mjs [--dir fingerprints] [--json] [--strict-corpus] [--no-corpus] [--allow-empty]");
    return 0;
  }

  const report = validateDirectory(opts.dir, {
    allowEmpty: opts.allowEmpty,
    skipCorpus: opts.skipCorpus,
    strictCorpus: opts.strictCorpus,
  });

  if (opts.json) {
    io.out(JSON.stringify(report, null, 2));
  } else {
    io.out(formatTextReport(report));
  }

  return report.ok ? 0 : 1;
}

const isDirectRun =
  process.argv[1] && resolve(process.argv[1]) === resolve(fileURLToPath(import.meta.url));
if (isDirectRun) {
  process.exit(runCli());
}
