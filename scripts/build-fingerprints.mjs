#!/usr/bin/env node
// Deterministic ShardX-Fingerprints.zip builder.
//
// Validates every `*.json` template in `--dir` (default `fingerprints`) using the
// strict anti-bot validator, then packs a byte-for-byte deterministic ZIP archive
// with forward-slash `shardx-fingerprints/<id>.json` entries, fixed DOS timestamps,
// LF-normalized UTF-8 JSON bytes, and sorted ASCII entry order.
//
// Usage: node scripts/build-fingerprints.mjs [--dir fingerprints] [--out ShardX-Fingerprints.zip] [--json]

import { createHash } from "node:crypto";
import { mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { deflateRawSync, inflateRawSync } from "node:zlib";
import { FINGERPRINTS_ZIP_TOP_DIR, validateDirectory } from "./fingerprint-schema.mjs";
import { formatTextReport } from "./validate-fingerprints.mjs";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const DEFAULT_DIR = resolve(ROOT, "fingerprints");
const DEFAULT_OUT = resolve(ROOT, "ShardX-Fingerprints.zip");

// Standard reproducible-builds DOS epoch: 1980-01-01 00:00:00.
const FIXED_DOS_TIME = 0x0000;
const FIXED_DOS_DATE = 0x0021;
const UTF8_FLAG = 0x0800;
const VERSION_MADE_BY_UNIX = (3 << 8) | 20;
const VERSION_NEEDED = 20;
const METHOD_STORE = 0;
const METHOD_DEFLATE = 8;
const DIR_EXTERNAL_ATTR = ((0o040755 << 16) | 0x10) >>> 0;
const FILE_EXTERNAL_ATTR = ((0o100644 << 16) | 0x20) >>> 0;

// Standard IEEE 802.3 CRC-32 table (works across every Node version without optional APIs).
const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

export function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC32_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

/**
 * Create a PKWARE APPNOTE 6.3.3 compliant, byte-for-byte deterministic ZIP buffer.
 * Each entry has `{ name: string, data?: Buffer, isDir?: boolean }`.
 */
export function createDeterministicZip(entries) {
  const localParts = [];
  const centralParts = [];
  let offset = 0;

  for (const entry of entries) {
    const isDir = Boolean(entry.isDir) || entry.name.endsWith("/");
    const nameBuf = Buffer.from(entry.name, "utf8");
    const rawData = isDir ? Buffer.alloc(0) : Buffer.isBuffer(entry.data) ? entry.data : Buffer.from(entry.data ?? "");
    const checksum = isDir ? 0 : crc32(rawData);

    let method = METHOD_STORE;
    let payload = rawData;
    if (!isDir && rawData.length > 0) {
      const deflated = deflateRawSync(rawData, { level: 9 });
      if (deflated.length < rawData.length) {
        method = METHOD_DEFLATE;
        payload = deflated;
      }
    }

    const localHeader = Buffer.alloc(30);
    localHeader.writeUInt32LE(0x04034b50, 0);
    localHeader.writeUInt16LE(VERSION_NEEDED, 4);
    localHeader.writeUInt16LE(UTF8_FLAG, 6);
    localHeader.writeUInt16LE(method, 8);
    localHeader.writeUInt16LE(FIXED_DOS_TIME, 10);
    localHeader.writeUInt16LE(FIXED_DOS_DATE, 12);
    localHeader.writeUInt32LE(checksum, 14);
    localHeader.writeUInt32LE(payload.length, 18);
    localHeader.writeUInt32LE(rawData.length, 22);
    localHeader.writeUInt16LE(nameBuf.length, 26);
    localHeader.writeUInt16LE(0, 28);

    const centralHeader = Buffer.alloc(46);
    centralHeader.writeUInt32LE(0x02014b50, 0);
    centralHeader.writeUInt16LE(VERSION_MADE_BY_UNIX, 4);
    centralHeader.writeUInt16LE(VERSION_NEEDED, 6);
    centralHeader.writeUInt16LE(UTF8_FLAG, 8);
    centralHeader.writeUInt16LE(method, 10);
    centralHeader.writeUInt16LE(FIXED_DOS_TIME, 12);
    centralHeader.writeUInt16LE(FIXED_DOS_DATE, 14);
    centralHeader.writeUInt32LE(checksum, 16);
    centralHeader.writeUInt32LE(payload.length, 20);
    centralHeader.writeUInt32LE(rawData.length, 24);
    centralHeader.writeUInt16LE(nameBuf.length, 28);
    centralHeader.writeUInt16LE(0, 30);
    centralHeader.writeUInt16LE(0, 32);
    centralHeader.writeUInt16LE(0, 34);
    centralHeader.writeUInt16LE(0, 36);
    centralHeader.writeUInt32LE(isDir ? DIR_EXTERNAL_ATTR : FILE_EXTERNAL_ATTR, 38);
    centralHeader.writeUInt32LE(offset, 42);

    localParts.push(localHeader, nameBuf, payload);
    centralParts.push(centralHeader, nameBuf);
    offset += localHeader.length + nameBuf.length + payload.length;
  }

  const centralDir = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralDir.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([...localParts, centralDir, eocd]);
}

/**
 * Minimal ZIP reader used for verification and tests (supports STORE and DEFLATE).
 */
export function readZipEntries(zipBuf) {
  let eocdPos = -1;
  const minPos = Math.max(0, zipBuf.length - 65557);
  for (let i = zipBuf.length - 22; i >= minPos; i--) {
    if (zipBuf.readUInt32LE(i) === 0x06054b50) {
      eocdPos = i;
      break;
    }
  }
  if (eocdPos === -1) throw new Error("Invalid ZIP: EOCD record not found");

  const entryCount = zipBuf.readUInt16LE(eocdPos + 10);
  const cdOffset = zipBuf.readUInt32LE(eocdPos + 16);
  const out = [];
  let pos = cdOffset;

  for (let i = 0; i < entryCount; i++) {
    if (zipBuf.readUInt32LE(pos) !== 0x02014b50) {
      throw new Error(`Invalid ZIP central directory signature at offset ${pos}`);
    }
    const method = zipBuf.readUInt16LE(pos + 10);
    const expectedCrc = zipBuf.readUInt32LE(pos + 16);
    const compSize = zipBuf.readUInt32LE(pos + 20);
    const uncompSize = zipBuf.readUInt32LE(pos + 24);
    const nameLen = zipBuf.readUInt16LE(pos + 28);
    const extraLen = zipBuf.readUInt16LE(pos + 30);
    const commentLen = zipBuf.readUInt16LE(pos + 32);
    const localOffset = zipBuf.readUInt32LE(pos + 42);
    const name = zipBuf.subarray(pos + 46, pos + 46 + nameLen).toString("utf8");
    pos += 46 + nameLen + extraLen + commentLen;

    if (zipBuf.readUInt32LE(localOffset) !== 0x04034b50) {
      throw new Error(`Invalid local header signature for ${name}`);
    }
    const lNameLen = zipBuf.readUInt16LE(localOffset + 26);
    const lExtraLen = zipBuf.readUInt16LE(localOffset + 28);
    const dataStart = localOffset + 30 + lNameLen + lExtraLen;
    const compBuf = zipBuf.subarray(dataStart, dataStart + compSize);

    let data;
    if (method === METHOD_STORE) {
      data = Buffer.from(compBuf);
    } else if (method === METHOD_DEFLATE) {
      data = inflateRawSync(compBuf);
    } else {
      throw new Error(`Unsupported ZIP compression method ${method} for ${name}`);
    }

    if (data.length !== uncompSize) {
      throw new Error(`Size mismatch for ${name}: expected ${uncompSize}, got ${data.length}`);
    }
    const actualCrc = crc32(data);
    if (actualCrc !== expectedCrc) {
      throw new Error(`CRC-32 mismatch for ${name}: expected ${expectedCrc.toString(16)}, got ${actualCrc.toString(16)}`);
    }
    out.push({ name, isDir: name.endsWith("/"), method, crc32: actualCrc, compressedSize: compSize, size: data.length, data });
  }
  return out;
}

/**
 * Validate `dir` and pack a deterministic `ShardX-Fingerprints.zip` at `out`.
 */
export function buildFingerprintsArchive({ dir = DEFAULT_DIR, out = DEFAULT_OUT, validateOptions = {} } = {}) {
  const report = validateDirectory(dir, validateOptions);
  if (!report.ok) {
    return { ok: false, report };
  }

  const jsonFiles = readdirSync(dir, { withFileTypes: true })
    .filter((d) => d.isFile() && d.name.endsWith(".json"))
    .map((d) => d.name)
    .sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));

  const zipEntries = [{ name: `${FINGERPRINTS_ZIP_TOP_DIR}/`, isDir: true }];
  let uncompressedBytes = 0;

  for (const filename of jsonFiles) {
    // Normalize CRLF -> LF so Windows git checkouts and Linux/macOS CI produce byte-identical ZIPs.
    const normalized = readFileSync(join(dir, filename), "utf8").replace(/\r\n/g, "\n");
    const data = Buffer.from(normalized, "utf8");
    uncompressedBytes += data.length;
    zipEntries.push({ name: `${FINGERPRINTS_ZIP_TOP_DIR}/${filename}`, data, isDir: false });
  }

  const zipBuffer = createDeterministicZip(zipEntries);
  mkdirSync(dirname(out), { recursive: true });
  const tmpOut = `${out}.tmp-${process.pid}`;
  writeFileSync(tmpOut, zipBuffer);
  try {
    renameSync(tmpOut, out);
  } catch (e) {
    rmSync(tmpOut, { force: true });
    throw e;
  }

  const sha256 = createHash("sha256").update(zipBuffer).digest("hex");
  const md5 = createHash("md5").update(zipBuffer).digest("hex");

  return {
    ok: true,
    dir,
    out,
    topDir: FINGERPRINTS_ZIP_TOP_DIR,
    count: jsonFiles.length,
    bytes: zipBuffer.length,
    uncompressedBytes,
    sha256,
    md5,
    byPlatform: report.byPlatform,
    warningCount: report.warningCount,
    report,
  };
}

export function parseArgs(argv) {
  const opts = {
    dir: DEFAULT_DIR,
    out: DEFAULT_OUT,
    json: false,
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
    } else if (arg === "--out") {
      const next = argv[++i];
      if (!next) throw new Error("--out requires a path argument");
      opts.out = resolve(process.cwd(), next);
    } else if (arg.startsWith("--out=")) {
      const val = arg.slice("--out=".length);
      if (!val) throw new Error("--out= requires a path argument");
      opts.out = resolve(process.cwd(), val);
    } else if (arg === "--json") {
      opts.json = true;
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

export function runCli(argv = process.argv.slice(2), io = { out: console.log, err: console.error }) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (e) {
    io.err(`build-fingerprints: ${e.message}`);
    return 2;
  }

  if (opts.help) {
    io.out("Usage: node scripts/build-fingerprints.mjs [--dir fingerprints] [--out ShardX-Fingerprints.zip] [--json] [--strict-corpus] [--no-corpus]");
    return 0;
  }

  const res = buildFingerprintsArchive({
    dir: opts.dir,
    out: opts.out,
    validateOptions: { skipCorpus: opts.skipCorpus, strictCorpus: opts.strictCorpus },
  });

  if (!res.ok) {
    if (opts.json) {
      io.out(JSON.stringify({ ok: false, report: res.report }, null, 2));
    } else {
      io.err(formatTextReport(res.report));
      io.err("build-fingerprints: aborted due to validation errors (archive not written)");
    }
    return 1;
  }

  if (opts.json) {
    const { report: _report, ...summary } = res;
    io.out(JSON.stringify(summary, null, 2));
  } else {
    const p = res.byPlatform;
    const ratio = res.uncompressedBytes > 0 ? ((res.bytes / res.uncompressedBytes) * 100).toFixed(1) : "0.0";
    io.out(
      [
        `Built ${res.out}`,
        `Templates: ${res.count} (Windows=${p.Windows}, macOS=${p.macOS}, Linux=${p.Linux}, Android=${p.Android})`,
        `Size:      ${res.bytes} bytes compressed / ${res.uncompressedBytes} bytes raw (${ratio}%)`,
        `SHA-256:   ${res.sha256}`,
        `MD5:       ${res.md5}`,
        ...(res.warningCount > 0 ? [`Warnings:  ${res.warningCount}`] : []),
      ].join("\n"),
    );
  }

  return 0;
}

const isDirectRun =
  process.argv[1] && resolve(process.argv[1]) === resolve(fileURLToPath(import.meta.url));
if (isDirectRun) {
  process.exit(runCli());
}
