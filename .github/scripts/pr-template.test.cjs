"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { validatePullRequestBody, formatFailureSummary, enforce } = require("./pr-template.js");

const VALID_BODY = `Related issue: Fixes #114

## Description
Replaces the outdated PR template and adds an automated workflow check.

## Verification
- \`node --test .github/scripts/pr-template.test.cjs\` passes.

Created with Gemini 4 Neon in T3 Code.
`;

test("accepts valid PR bodies including CodeRabbit footer blocks", () => {
  assert.deepEqual(validatePullRequestBody(VALID_BODY), { valid: true, errors: [] });
  const withCodeRabbit = `${VALID_BODY}\n<!-- This is an auto-generated comment: release notes by coderabbit.ai -->\n## Summary by CodeRabbit\n<!-- end of auto-generated comment: release notes by coderabbit.ai -->\n`;
  assert.deepEqual(validatePullRequestBody(withCodeRabbit), { valid: true, errors: [] });
});

test("rejects unedited template, empty body, placeholders, misplaced lines, and empty sections", () => {
  const templateBody = fs.readFileSync(path.join(__dirname, "..", "pull_request_template.md"), "utf8");
  assert.equal(validatePullRequestBody(templateBody).valid, false);
  assert.equal(validatePullRequestBody("   \n<!-- comment -->\n").valid, false);

  for (const [body, expected] of [
    ["## Description\nText.\n\nRelated issue: #1\n\n## Verification\nOk.\n\nCreated with X in Y.", "first line must start with `Related issue:`"],
    ["Related issue: <link>\n\n## Description\nOk.\n\n## Verification\nOk.\n\nCreated with <m> in <h>.", "`Related issue:` must include"],
    ["Related issue: None\n\n## Description\nOk.\n\nCreated with X in Y.\n\n## Verification\nOk.", "last line must be an attribution line"],
    ["Related issue: None\n\n## Description\nOk.\n\n## Verification\n<!-- empty -->\n\nCreated with X in Y.", "Required section `## Verification` cannot be empty."],
    ["Related issue: None\n\n```md\n## Description\n## Verification\n```\n\nCreated with X in Y.", "Missing required section `## Description`"],
  ]) {
    const res = validatePullRequestBody(body);
    assert.equal(res.valid, false);
    assert.ok(res.errors.some((e) => e.includes(expected)), `Expected "${expected}" in ${JSON.stringify(res.errors)}`);
  }
});

test("enforce succeeds on valid PR and reports summary on invalid PR", async () => {
  let infoMsg = null, failedMsg = null, writtenSummary = null;
  const makeCore = () => ({
    info: (m) => { infoMsg = m; },
    setFailed: (m) => { failedMsg = m; },
    summary: { addRaw: (raw) => ({ async write() { writtenSummary = raw; } }) },
  });

  await enforce({ context: { payload: { pull_request: { number: 42, body: VALID_BODY } } }, core: makeCore() });
  assert.match(infoMsg, /PR #42 matches/);
  assert.equal(failedMsg, null);

  await enforce({ context: { payload: { pull_request: { number: 43, body: "Incomplete" } } }, core: makeCore() });
  assert.ok(failedMsg?.includes("PR description does not match"));
  assert.ok(writtenSummary?.includes("## PR template check failed"));
  assert.equal(formatFailureSummary(["Example error"]).includes("- Example error"), true);
});
