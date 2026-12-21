// Fork auto-update helper: derives the Sparkle Ed25519 public key, builds & signs
// appcast XML pointing to GitHub Releases, and generates in-app bilingual release notes.
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import {
  publicKey,
  signBytes,
  signFeed,
  signingKey,
  verificationKey,
  verifyFeed,
} from "../common/update-signing.mjs";

const escapeXml = (value) =>
  String(value)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");

function parseArgs(argv) {
  const opts = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg.startsWith("--")) {
      const val = argv[i + 1];
      if (val === undefined || val.startsWith("--")) {
        throw new Error(`Missing value for ${arg}`);
      }
      opts[arg.slice(2)] = val;
      i += 1;
    }
  }
  return opts;
}

function cmdPublicKey() {
  const key = signingKey();
  process.stdout.write(`${publicKey(key)}\n`);
}

function cmdAppcast(opts) {
  for (const name of ["dmg", "version", "arch", "download-url", "out"]) {
    if (!opts[name]) throw new Error(`--${name} is required`);
  }
  const dmgPath = opts.dmg;
  if (!existsSync(dmgPath) || !statSync(dmgPath).isFile() || !statSync(dmgPath).size) {
    throw new Error(`Missing or empty DMG: ${dmgPath}`);
  }
  const version = opts.version;
  const arch = opts.arch;
  if (arch !== "arm64" && arch !== "x86_64") {
    throw new Error(`Unsupported macOS arch: ${arch}`);
  }
  const minMacos = opts["min-macos"] || "11.0";
  const key = signingKey();
  const dmgBytes = readFileSync(dmgPath);
  const dmgSignature = signBytes(dmgBytes, key);
  const dmgSize = dmgBytes.length;

  const xml =
    `<?xml version="1.0" encoding="utf-8"?>\n` +
    `<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">\n` +
    `  <channel>\n` +
    `    <title>winc</title>\n` +
    `    <item>\n` +
    `      <title>${escapeXml(version)}</title>\n` +
    `      <sparkle:version>${escapeXml(version)}</sparkle:version>\n` +
    `      <sparkle:shortVersionString>${escapeXml(version)}</sparkle:shortVersionString>\n` +
    `      <sparkle:minimumSystemVersion>${escapeXml(minMacos)}</sparkle:minimumSystemVersion>\n` +
    `      <enclosure url="${escapeXml(opts["download-url"])}" length="${dmgSize}" type="application/octet-stream" sparkle:os="macos" arch="${escapeXml(arch)}" sparkle:edSignature="${dmgSignature}"/>\n` +
    `    </item>\n` +
    `  </channel>\n` +
    `</rss>\n`;

  const feed = signFeed(xml, key);
  if (!verifyFeed(feed, verificationKey(publicKey(key)))) {
    throw new Error("Appcast signature self-verification failed");
  }

  mkdirSync(dirname(opts.out), { recursive: true });
  writeFileSync(opts.out, feed, "utf8");
  process.stdout.write(`Signed appcast written to ${opts.out} (dmg ${dmgSize} bytes)\n`);
}

function splitHistorySections(text, currentVersion, maxSections = 14) {
  if (!text) return [];
  const lines = text.split("\n");
  const sections = [];
  let buf = null;
  for (const line of lines) {
    if (/^## \d/.test(line)) {
      if (buf) sections.push(buf.join("\n").trimEnd());
      buf = [line];
    } else if (buf) {
      buf.push(line);
    }
  }
  if (buf) sections.push(buf.join("\n").trimEnd());
  return sections
    .filter((section) => !section.startsWith(`## ${currentVersion} `))
    .slice(0, maxSections);
}

function loadPrevious(path) {
  if (!path || !existsSync(path)) return "";
  try {
    const content = readFileSync(path, "utf8");
    return /^## \d/m.test(content) ? content : "";
  } catch {
    return "";
  }
}

function cmdNotes(opts) {
  for (const name of ["version", "date", "out-dir"]) {
    if (!opts[name]) throw new Error(`--${name} is required`);
  }
  const version = opts.version;
  const date = opts.date;
  const upstreamSha = opts["upstream-sha"] || "";
  const rawCommits =
    opts["log-file"] && existsSync(opts["log-file"])
      ? readFileSync(opts["log-file"], "utf8")
          .split("\n")
          .map((line) => line.trim())
          .filter(Boolean)
          .map((line) => line.replace(/^#+\s*/, ""))
      : [];

  const bulletLines = rawCommits.length
    ? rawCommits.map((line) => `- ${line}`).join("\n")
    : null;

  const zhHead = [
    `## ${version} · ${date}`,
    "",
    upstreamSha
      ? `- 基于上游 \`DEEIX-AI/Winc\`（\`${upstreamSha}\`）同步并自动构建`
      : "- 自动构建的二开版本（包含 Markdown 接口调试模块）",
    ...(bulletLines ? [bulletLines] : []),
  ].join("\n");

  const enHead = [
    `## ${version} · ${date}`,
    "",
    upstreamSha
      ? `- Synced with upstream \`DEEIX-AI/Winc\` (\`${upstreamSha}\`) and auto-built`
      : "- Auto-built fork release (with Markdown-first API debugging module)",
    ...(bulletLines ? [bulletLines] : []),
  ].join("\n");

  const prevZh = splitHistorySections(loadPrevious(opts["prev-zh"]), version);
  const prevEn = splitHistorySections(loadPrevious(opts["prev-en"]), version);

  const zhContent = `${[zhHead, ...prevZh].join("\n\n")}\n`;
  const enContent = `${[enHead, ...prevEn].join("\n\n")}\n`;

  mkdirSync(opts["out-dir"], { recursive: true });
  writeFileSync(join(opts["out-dir"], "zh-cn.md"), zhContent, "utf8");
  writeFileSync(join(opts["out-dir"], "en.md"), enContent, "utf8");
  process.stdout.write(`Release notes written to ${opts["out-dir"]}\n`);
}

function main() {
  const [subcommand, ...rest] = process.argv.slice(2);
  const opts = parseArgs(rest);
  switch (subcommand) {
    case "public-key":
      cmdPublicKey();
      break;
    case "appcast":
      cmdAppcast(opts);
      break;
    case "notes":
      cmdNotes(opts);
      break;
    default:
      throw new Error("Usage: sign-fork-update.mjs <public-key|appcast|notes> [options]");
  }
}

try {
  main();
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
