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

// Strip HTML comments outside fenced code blocks while keeping line structure.
function stripVisibleComments(markdown) {
  const withoutBotBlocks = (markdown || "").replace(CODERABBIT_BLOCK_RE, "");
  const lines = withoutBotBlocks.split(/\r?\n/);
  const result = [];
  let fence = null;
  let inComment = false;

  for (const rawLine of lines) {
    if (!inComment) {
      const fenceMatch = rawLine.match(/^ {0,3}(`{3,}|~{3,})/);
      if (!fence && fenceMatch) {
        fence = { char: fenceMatch[1][0], length: fenceMatch[1].length };
        result.push({ text: rawLine, inCode: true });
        continue;
      }
      if (fence) {
        const closeMatch = rawLine.match(
          new RegExp(`^ {0,3}${fence.char}{${fence.length},}[ \\t]*$`)
        );
        result.push({ text: rawLine, inCode: true });
        if (closeMatch) fence = null;
        continue;
      }
    }

    let line = rawLine;
    let out = "";
    let i = 0;
    while (i < line.length) {
      if (inComment) {
        const end = line.indexOf("-->", i);
        if (end === -1) {
          i = line.length;
        } else {
          inComment = false;
          i = end + 3;
        }
      } else {
        const start = line.indexOf("<!--", i);
        if (start === -1) {
          out += line.slice(i);
          i = line.length;
        } else {
          out += line.slice(i, start);
          inComment = true;
          i = start + 4;
        }
      }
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
