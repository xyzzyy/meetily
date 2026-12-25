"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const {
  validatePullRequestBody,
  formatFailureSummary,
  enforce,
} = require("./pr-template.js");

test("accepts a full PR description with all sections", () => {
  const body = `Related issue: Fixes #114

## Description
Replaces the outdated PR template and adds an automated workflow check.

## Verification
- \`node --test .github/scripts/pr-template.test.cjs\` passes.

## Risks and limitations
Existing open PRs may need a description update after merge.

## Additional notes
Modeled on the existing issue template workflow.

Created with Gemini 4 Neon in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, true);
  assert.deepEqual(result.errors, []);
});

test("accepts a minimal PR description without optional sections", () => {
  const body = `Related issue: None

## Description
Fixes a typo in the build script.

## Verification
Ran the build script locally and confirmed exit code 0.

Created with Claude Opus in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, true);
  assert.deepEqual(result.errors, []);
});

test("ignores auto-appended CodeRabbit summary blocks at the bottom", () => {
  const body = `Related issue: #133

## Description
Keeps Nemotron sentences intact across brief pauses.

## Verification
All 605 Rust tests and 70 Playwright tests pass.

Created with GPT-6.1 Sol in T3 Code.

<!-- This is an auto-generated comment: release notes by coderabbit.ai -->

<!-- coderabbit-ai-generated:v1 -->

## Summary by CodeRabbit

* **Improvements**
  * Better sentence grouping.

<!-- end of auto-generated comment: release notes by coderabbit.ai -->
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, true);
  assert.deepEqual(result.errors, []);
});

test("allows subheadings and fenced code blocks inside required sections", () => {
  const body = `Related issue: https://github.com/xyzzyy/meetily/issues/114

## Description
Updates the template.

### Details
\`\`\`markdown
## Verification
Example block inside code
\`\`\`

## Verification
\`\`\`
node --test .github/scripts/pr-template.test.cjs
\`\`\`

Created with Gemini 4 Neon in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, true);
  assert.deepEqual(result.errors, []);
});

test("rejects the unedited template file itself", () => {
  const templatePath = path.join(__dirname, "..", "pull_request_template.md");
  const templateBody = fs.readFileSync(templatePath, "utf8");
  const result = validatePullRequestBody(templateBody);

  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("Related issue:")));
  assert.ok(result.errors.some((e) => e.includes("## Description")));
  assert.ok(result.errors.some((e) => e.includes("## Verification")));
  assert.ok(result.errors.some((e) => e.includes("Created with")));
});

test("rejects empty PR body", () => {
  const result = validatePullRequestBody("   \n<!-- just a comment -->\n");
  assert.equal(result.valid, false);
  assert.equal(result.errors.length, 1);
});

test("requires Related issue to be the first non-empty line", () => {
  const body = `## Description
Forgot to put related issue first.

Related issue: Fixes #114

## Verification
Ran tests.

Created with Gemini 4 Neon in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("first line must start with `Related issue:`")));
});

test("rejects placeholder values in Related issue and Created with", () => {
  const body = `Related issue: <link, if applicable>

## Description
Real description.

## Verification
Real verification.

Created with <model> in <harness>.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("`Related issue:` must include")));
  assert.ok(result.errors.some((e) => e.includes("`Created with` must specify")));
});

test("requires Created with to be the last non-empty line", () => {
  const body = `Related issue: Fixes #114

## Description
Real description.

Created with Gemini 4 Neon in T3 Code.

## Verification
Real verification.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("last line must be an attribution line")));
});

test("does not let Created with satisfy an empty Verification section", () => {
  const body = `Related issue: Fixes #114

## Description
Real description.

## Verification
<!-- nothing written here -->

Created with Gemini 4 Neon in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("Required section `## Verification` cannot be empty.")));
});

test("does not let optional sections satisfy missing or empty required sections", () => {
  const body = `Related issue: Fixes #114

## Description
Real description.

## Verification

## Additional notes
This text is in Additional notes, not Verification.

Created with Gemini 4 Neon in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("Required section `## Verification` cannot be empty.")));
});

test("headings inside fenced code blocks do not satisfy required sections", () => {
  const body = `Related issue: Fixes #114

\`\`\`markdown
## Description
Not a real section

## Verification
Not a real section
\`\`\`

Created with Gemini 4 Neon in T3 Code.
`;

  const result = validatePullRequestBody(body);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some((e) => e.includes("Missing required section `## Description`")));
  assert.ok(result.errors.some((e) => e.includes("Missing required section `## Verification`")));
});

const bodyWithDescription = (description) => `Related issue: None

## Description
${description}

## Verification
Ran the tests.

Created with by hand.
`;

test("shows comment markers in code spans and unclosed ones in text", () => {
  for (const description of [
    "Strip `<!--` from notes.",
    "Strip ``a ` <!--`` from notes.",
    "Strip <!-- from notes.",
    "Strip `<!--` and `-->` <!-- hidden --> from notes.",
  ]) {
    assert.deepEqual(validatePullRequestBody(bodyWithDescription(description)).errors, [], description);
  }
});

test("still hides comments that follow a code span or span lines", () => {
  for (const description of ["<!-- `x` -->", "<!-- one\n\ntwo -->", "<!-- never closed"]) {
    assert.equal(validatePullRequestBody(bodyWithDescription(description)).valid, false, description);
  }
  const body = bodyWithDescription("Use `x`. <!-- hidden\n## Verification\n-->").replace("Ran the tests.", "");
  assert.deepEqual(validatePullRequestBody(body).errors, ["Required section `## Verification` cannot be empty."]);
});

test("recognizes code fences that open on a list-item line", () => {
  for (const description of [
    "- ```text\n  run\n  ```",
    "10. ~~~\n    ## Verification\n    ~~~",
    "- one\n  - ```\n    run\n    ```",
    "- ```text\n  never closed",
  ]) {
    assert.deepEqual(validatePullRequestBody(bodyWithDescription(description)).errors, [], description);
  }
  const fenced = "Related issue: None\n\n- ```\n  ## Description\n  a\n  ## Verification\n  b\n  ```\n\nCreated with by hand.";
  assert.equal(validatePullRequestBody(fenced).errors.length, 2);
});

test("a large body of unfinished comments and code spans does not stall validation", () => {
  const start = Date.now();
  validatePullRequestBody("a <!--\n".repeat(9000));
  validatePullRequestBody("- ".repeat(30000) + "x");
  assert.ok(Date.now() - start < 5000);
});

test("enforce succeeds on valid PR and fails with summary on invalid PR", async () => {
  let infoMsg = null;
  let failedMsg = null;
  let writtenSummary = null;

  const makeCore = () => ({
    info(msg) {
      infoMsg = msg;
    },
    setFailed(msg) {
      failedMsg = msg;
    },
    summary: {
      addRaw(raw) {
        return {
          async write() {
            writtenSummary = raw;
          },
        };
      },
    },
  });

  await enforce({
    context: {
      payload: {
        pull_request: {
          number: 42,
          body: `Related issue: Fixes #114\n\n## Description\nChange.\n\n## Verification\nTested.\n\nCreated with Gemini 4 Neon in T3 Code.`,
        },
      },
    },
    core: makeCore(),
  });
  assert.match(infoMsg, /PR #42 matches/);
  assert.equal(failedMsg, null);

  infoMsg = null;
  await enforce({
    context: {
      payload: {
        pull_request: {
          number: 43,
          body: "Incomplete body",
        },
      },
    },
    core: makeCore(),
  });
  assert.ok(failedMsg && failedMsg.includes("PR description does not match"));
  assert.ok(writtenSummary && writtenSummary.includes("## PR template check failed"));
  assert.equal(
    formatFailureSummary(["Example error"]).includes("- Example error"),
    true
  );
});
