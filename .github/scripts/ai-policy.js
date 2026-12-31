// Shared AI-assistance policy checks for pull requests and commit messages:
//
// - findAiCoAuthors(message): returns `Co-Authored-By:` lines that credit AI tools, models, or bots.
// - checkAiDisclosure(body): requires both `AI Model` and `AI Harness` when a pull request body
//   keeps the `## AI assistance` section/fields or indicates AI assistance was used.

const CO_AUTHOR_LINE = /^\s*co-authored-by\s*:\s*(.+)$/i;

const AI_EMAIL = new RegExp(
  [
    "@anthropic\\.com\\b",
    "@openai\\.com\\b",
    "@cursor\\.(?:com|sh)\\b",
    "@aider\\.chat\\b",
    "@codeium\\.com\\b",
    "@windsurf\\.(?:ai|com)\\b",
    "@cognition\\.(?:ai|dev)\\b",
    "@factory\\.ai\\b",
    "@augmentcode\\.com\\b",
    "@deepseek\\.com\\b",
    "copilot@github\\.com\\b",
    "<[^>]*\\b(?:claude|copilot|chatgpt|openai|codex|cursoragent|gemini|antigravity|aider|windsurf|codeium|deepseek|opencode|cody)\\b[^>]*@",
  ].join("|"),
  "i",
);

const AI_NAME = new RegExp(
  [
    "\\bclaude(?:[\\s_-]+(?:code|opus|sonnet|haiku|\\d))",
    "\\bcopilot\\b",
    "\\bchatgpt\\b",
    "\\bopenai\\b",
    "\\bcodex\\b",
    "\\bcursor(?:\\s+agent)?\\b",
    "\\bgemini(?:[\\s_-]+(?:cli|code|pro|flash|\\d))",
    "\\bantigravity\\b",
    "\\baider\\b",
    "\\bwindsurf\\b",
    "\\bcodeium\\b",
    "\\bdeepseek\\b",
    "\\bopencode\\b",
    "\\bamazon[\\s_-]+q\\b",
    "\\bdevin(?:\\s+ai)?\\b",
    "\\bcline\\b",
    "\\broo[\\s_-]+code\\b",
  ].join("|"),
  "i",
);

const AI_SECTION = /^#{1,6}\s+ai\s+assistance\b/im;
const AI_FIELD = /^\s*(?:[-*]\s*)?(?:\*\*)?\s*ai\s*(?:model|模型|harness)\s*(?:\*\*)?\s*[:：]/im;
const AI_MARKER =
  /\b(?:generated|created|authored|written|assisted)\s+(?:with|by)\b[^\n]*\b(?:claude|copilot|chatgpt|openai|codex|cursor|gemini|antigravity|aider|windsurf|codeium|deepseek|opencode|cline|roo[\s_-]+code|devin|ai)\b/i;

const AI_MODEL_FIELD =
  /^\s*(?:[-*]\s*)?(?:\*\*)?\s*ai\s*(?:model|模型)\s*(?:\*\*)?\s*[:：](.*)$/im;
const AI_HARNESS_FIELD =
  /^\s*(?:[-*]\s*)?(?:\*\*)?\s*ai\s*harness\s*(?:\*\*)?\s*[:：](.*)$/im;

function isAiCoAuthor(value) {
  if (/\[bot\]/i.test(value)) return true;
  if (AI_EMAIL.test(value)) return true;
  const angle = value.indexOf("<");
  const displayName = (angle === -1 ? value : value.slice(0, angle)).trim();
  return AI_NAME.test(displayName);
}

function findAiCoAuthors(message) {
  const offending = [];
  for (const line of String(message ?? "").split(/\r?\n/)) {
    const match = line.match(CO_AUTHOR_LINE);
    if (match && isAiCoAuthor(match[1])) offending.push(line.trim());
  }
  return offending;
}

function fieldValue(text, pattern) {
  const match = text.match(pattern);
  if (!match) return "";
  return match[1].trim().replace(/^[*`\s]+|[*`\s]+$/g, "").trim();
}

function checkAiDisclosure(body) {
  const clean = String(body ?? "").replace(/<!--[\s\S]*?-->/g, "");
  const indicated =
    AI_SECTION.test(clean) ||
    AI_FIELD.test(clean) ||
    AI_MARKER.test(clean) ||
    findAiCoAuthors(clean).length > 0;
  if (!indicated) return { ok: true, missing: [] };

  const missing = [];
  if (!fieldValue(clean, AI_MODEL_FIELD)) missing.push("AI Model");
  if (!fieldValue(clean, AI_HARNESS_FIELD)) missing.push("AI Harness");
  return { ok: missing.length === 0, missing };
}

module.exports = { findAiCoAuthors, checkAiDisclosure };
