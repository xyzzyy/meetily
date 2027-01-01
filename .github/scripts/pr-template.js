"use strict";

// Shared validation for .github/pull_request_template.md.
// Used by .github/workflows/pr-template-enforce.yml.
// Keep this file dependency-free so the workflow can load it after checkout.

const REQUIRED_SECTIONS = ["Description", "Verification"];
const OPTIONAL_SECTIONS = ["Risks and limitations", "Additional notes"];
const KNOWN_SECTIONS = new Set(
  [...REQUIRED_SECTIONS, ...OPTIONAL_SECTIONS].map((name) => name.toLowerCase())
);

const CODERABBIT_BLOCK_RE =
  /<!--\s*This is an auto-generated comment:[\s\S]*?<!--\s*end of auto-generated comment:[\s\S]*?-->/gi;

const RELATED_ISSUE_RE = /^Related issue:\s*(.*)$/i;
const CREATED_WITH_RE = /^Created with\b(.*)$/i;

function isPlaceholderValue(value) {
  const cleaned = value.trim().replace(/^[.\s]+|[.\s]+$/g, "");
  if (!cleaned) return true;
  if (/^<[^>]+>(?:\s+in\s+<[^>]+>)?$/i.test(cleaned)) return true;
  if (/^\[[^\]]+\]$/.test(cleaned)) return true;
  return false;
}

// A code fence, on its own line or directly after list markers ("- ```text").
const FENCE_RE = /^([ \t]*(?:(?:[-*+]|\d{1,9}[.)])[ \t]+)+| {0,3})(`{3,}|~{3,})/;

function indentWidth(text) {
  return text.match(/^[ \t]*/)[0].replace(/\t/g, "    ").length;
}

// Strip HTML comments outside code blocks and code spans while keeping line structure.
function stripVisibleComments(markdown) {
  const withoutBotBlocks = (markdown || "").replace(CODERABBIT_BLOCK_RE, "");
  const lines = withoutBotBlocks.split(/\r?\n/);
  const result = [];
  let fence = null;
  let inComment = false;

  // Whether a later line of the same paragraph closes a comment.
  const closesLater = new Array(lines.length).fill(false);
  for (let i = lines.length - 2; i >= 0; i--) {
    const next = lines[i + 1];
    closesLater[i] = next.trim() !== "" && (next.includes("-->") || closesLater[i + 1]);
  }

  for (const [index, line] of lines.entries()) {
    // A fence in a list item ends when the item does.
    if (fence && line.trim() && indentWidth(line) < fence.indent) fence = null;

    if (fence) {
      const closeMatch = line.trim().match(/^(`{3,}|~{3,})$/);
      result.push({ text: line, inCode: true });
      if (
        closeMatch &&
        closeMatch[1][0] === fence.char &&
        closeMatch[1].length >= fence.length &&
        indentWidth(line) <= fence.indent + 3
      ) {
        fence = null;
      }
      continue;
    }
    const fenceMatch = !inComment && line.match(FENCE_RE);
    if (fenceMatch) {
      const [, prefix, marker] = fenceMatch;
      fence = {
        char: marker[0],
        length: marker.length,
        indent: prefix.trim() ? prefix.replace(/\t/g, "    ").length : 0,
      };
      result.push({ text: line, inCode: true });
      continue;
    }

    let out = "";
    let i = 0;
    while (i < line.length) {
      if (inComment) {
        const end = line.indexOf("-->", i);
        if (end === -1) break;
        inComment = false;
        i = end + 3;
        continue;
      }
      const token = line.slice(i).match(/<!--|`+/);
      if (!token) {
        out += line.slice(i);
        break;
      }
      const start = i + token.index;
      let next = start + token[0].length;
      if (token[0] === "<!--") {
        // At the start of a line, an unclosed comment hides everything after
        // it. Within text, GitHub shows an unclosed `<!--` as written.
        const opensBlock = /^ {0,3}$/.test(line.slice(0, start));
        inComment = opensBlock || line.includes("-->", next) || closesLater[index];
      } else {
        // Skip a code span: it ends at the next run of the same length.
        const rest = line.slice(next);
        const close = [...rest.matchAll(/`+/g)].find((run) => run[0].length === token[0].length);
        if (close) next += close.index + close[0].length;
      }
      out += line.slice(i, inComment ? start : next);
      i = next;
    }

    result.push({ text: out, inCode: false });
  }

  return result;
}

function validatePullRequestBody(body) {
  const errors = [];
  const lines = stripVisibleComments(body);

  const nonEmptyIndices = [];
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].text.trim().length > 0) {
      nonEmptyIndices.push(i);
    }
  }

  if (nonEmptyIndices.length === 0) {
    return {
      valid: false,
      errors: [
        'PR description is empty. Follow `.github/pull_request_template.md` (`Related issue:`, `## Description`, `## Verification`, and `Created with ...`).',
      ],
    };
  }

  const firstIdx = nonEmptyIndices[0];
  const lastIdx = nonEmptyIndices[nonEmptyIndices.length - 1];
  const firstLine = lines[firstIdx];
  const lastLine = lines[lastIdx];

  const ignoredIndices = new Set();

  // 1. Related issue must be the first non-empty line.
  const relatedMatch = !firstLine.inCode
    ? firstLine.text.trim().match(RELATED_ISSUE_RE)
    : null;
  if (!relatedMatch) {
    errors.push(
      'The first line must start with `Related issue:` (e.g., `Related issue: Fixes #123` or `Related issue: None`).'
    );
  } else {
    ignoredIndices.add(firstIdx);
    if (isPlaceholderValue(relatedMatch[1])) {
      errors.push(
        '`Related issue:` must include a link/reference (e.g., `Fixes #123`) or `None`.'
      );
    }
  }

  // 2. Created with must be the last non-empty line (and distinct from first line).
  const createdMatch =
    lastIdx !== firstIdx && !lastLine.inCode
      ? lastLine.text.trim().match(CREATED_WITH_RE)
      : null;
  if (!createdMatch) {
    errors.push(
      'The last line must be an attribution line starting with `Created with` (e.g., `Created with <model> in <harness>.` or `Created with by hand.`).'
    );
  } else {
    ignoredIndices.add(lastIdx);
    if (isPlaceholderValue(createdMatch[1])) {
      errors.push(
        '`Created with` must specify how the PR was created (e.g., `Created with <model> in <harness>.`).'
      );
    }
  }

  // 3. Parse known level-2 sections outside fenced code blocks.
  const sections = new Map();
  let current = null;

  for (let i = 0; i < lines.length; i++) {
    if (ignoredIndices.has(i)) continue;
    const { text, inCode } = lines[i];

    if (!inCode) {
      const headingMatch = text.match(/^ {0,3}##[ \t]+(.+?)[ \t]*#*[ \t]*$/);
      if (headingMatch) {
        const key = headingMatch[1].trim().toLowerCase();
        if (KNOWN_SECTIONS.has(key)) {
          current = key;
          if (!sections.has(current)) sections.set(current, []);
          continue;
        }
      }
    }

    if (current) {
      sections.get(current).push(text);
    }
  }

  for (const name of REQUIRED_SECTIONS) {
    const key = name.toLowerCase();
    if (!sections.has(key)) {
      errors.push(`Missing required section \`## ${name}\`.`);
      continue;
    }
    const content = sections.get(key).join("\n").trim();
    if (!content) {
      errors.push(`Required section \`## ${name}\` cannot be empty.`);
    }
  }

  return {
    valid: errors.length === 0,
    errors,
  };
}

function formatFailureSummary(errors) {
  const lines = [
    "## PR template check failed",
    "",
    "Please update the pull request description to match `.github/pull_request_template.md`:",
    "",
    ...errors.map((err) => `- ${err}`),
    "",
    "Required structure:",
    "- First line: `Related issue: <link, #123, or None>`",
    "- `## Description` with non-empty details",
    "- `## Verification` with checks performed and results",
    "- Optional: `## Risks and limitations`, `## Additional notes`",
    "- Last line: `Created with <model> in <harness>.`",
  ];
  return lines.join("\n");
}

async function enforce({ context, core }) {
  const pr = context && context.payload && context.payload.pull_request;
  if (!pr) {
    core.setFailed("No pull_request payload found in event context.");
    return;
  }

  const result = validatePullRequestBody(pr.body || "");
  if (result.valid) {
    core.info(`PR #${pr.number} matches the PR template.`);
    return;
  }

  const summary = formatFailureSummary(result.errors);
  if (core.summary && typeof core.summary.addRaw === "function") {
    await core.summary.addRaw(summary).write();
  }
  core.setFailed(`PR description does not match the PR template:\n- ${result.errors.join("\n- ")}`);
}

module.exports = {
  REQUIRED_SECTIONS,
  OPTIONAL_SECTIONS,
  validatePullRequestBody,
  formatFailureSummary,
  enforce,
};
