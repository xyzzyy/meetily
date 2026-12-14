const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { test } = require("node:test");

const root = path.resolve(__dirname, "../..");
process.env.GITHUB_WORKSPACE = root;
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;

function loadJob(file, job) {
  const workflow = fs.readFileSync(path.join(root, ".github/workflows", file), "utf8");
  const block = workflow.match(new RegExp(`^  ${job}:\\n([\\s\\S]*?)(?=^  [\\w-]+:|$(?![\\s\\S]))`, "m"));
  assert.ok(block, `Missing job: ${job}`);
  const lines = block[1].split("\n");
  const start = lines.findIndex((line) => line.trim() === "script: |");
  const indent = lines[start].match(/^ */)[0].length + 2;
  const script = [];
  for (const line of lines.slice(start + 1)) {
    if (line.trim() && !line.startsWith(" ".repeat(indent))) break;
    script.push(line.slice(indent));
  }
  const run = new AsyncFunction("context", "github", "core", "require", script.join("\n"));
  const guardIndex = lines.findIndex((line) => line.startsWith("    if:"));
  let guard = lines[guardIndex].slice("    if:".length).trim();
  if (guard === ">-") {
    const parts = [];
    for (const line of lines.slice(guardIndex + 1)) {
      if (!line.startsWith("      ")) break;
      parts.push(line.trim());
    }
    guard = parts.join(" ");
  }
  const allowed = new Function("github", "contains", `return (${guard});`);
  const shouldRun = (fixture) => {
    const contains = (value, search) => String(value || "").toLowerCase().includes(search.toLowerCase());
    return allowed({ event_name: fixture.context.eventName, event: fixture.context.payload }, contains);
  };
  const runJob = async (fixture) => { if (shouldRun(fixture)) await run(fixture.context, fixture.github, fixture.core, require); };
  runJob.shouldRun = shouldRun;
  return runJob;
}

const enforce = loadJob("issue-enforce.yml", "enforce");
const reopen = loadJob("issue-grace.yml", "reopen");
const sweep = loadJob("issue-grace.yml", "sweep");
const INVALID = "invalid-template";
const GRACE = "template-grace";
const completeBody = [
  "### Bug Description", "The app stops.",
  "### Current Behavior", "The app does not open.",
  "### Expected Behavior", "The app opens.",
  "### Steps to Reproduce", "Start the app.",
  "### Environment", "macOS 15",
  "### Checklist",
  "- [x] I have described the issue clearly",
  "- [x] I have searched for similar issues",
].join("\n");

function fixture(options = {}) {
  const issue = {
    number: 1, title: "[BUG] The app stops", body: "### Bug Description\nThe app stops.",
    state: "open", user: { login: "author" }, author_association: "NONE", labels: [], ...options.issue,
  };
  const issues = new Map([[issue.number, issue]]);
  const calls = [];
  const comments = (options.comments || []).map((body, id) => ({ id, body, user: { type: "Bot" } }));
  const context = {
    repo: { owner: "owner", repo: "repo" }, actor: "author", runId: 5000,
    eventName: options.eventName || "issues",
    payload: {
      action: options.action || "opened",
      issue: structuredClone(issue),
      comment: { id: 100, body: "/reopen", user: { login: options.commenter || "author" } },
      inputs: { dry_run: "false" },
    },
  };
  const labels = (number = issue.number) => issues.get(number).labels.map((l) => l.name || l);
  const github = {
    rest: {
      issues: {
        get: async (args) => ({ data: structuredClone(issues.get(args.issue_number)) }),
        listForRepo: async (args) => ({
          data: structuredClone(Array.from(issues.values()).filter((i) => i.state === args.state && (!args.labels || labels(i.number).includes(args.labels)))),
        }),
        listComments: async () => ({ data: structuredClone(comments) }),
        createComment: async ({ body, issue_number }) => {
          calls.push({ method: "createComment", body, issue_number });
          comments.push({ id: 200 + comments.length, body, user: { type: "Bot" } });
        },
        addLabels: async ({ labels: added, issue_number }) => {
          for (const l of added) if (!labels(issue_number).includes(l)) issues.get(issue_number).labels.push({ name: l });
        },
        removeLabel: async ({ name, issue_number }) => {
          const live = issues.get(issue_number);
          live.labels = live.labels.filter((l) => (l.name || l) !== name);
        },
        createLabel: async () => {},
        update: async (args) => {
          calls.push({ method: "update", ...args });
          if (args.state) issues.get(args.issue_number).state = args.state;
        },
      },
      repos: {
        getCollaboratorPermissionLevel: async () => ({ data: options.permission || { permission: "read", role_name: "read" } }),
      },
    },
    paginate: async (method, args) => (await method({ ...args, page: 1 })).data,
  };
  const core = { notice: () => {}, info: () => {}, warning: (m) => calls.push({ method: "warning", m }) };
  return { context, github, core, issue, calls, comments, labels };
}

test("enforce closes invalid issues and accepts complete issues", async () => {
  const invalid = fixture({ action: "opened" });
  await enforce(invalid);
  assert.equal(invalid.issue.state, "closed");
  assert.ok(invalid.labels().includes(INVALID));

  const valid = fixture({ action: "opened", issue: { body: completeBody } });
  await enforce(valid);
  assert.equal(valid.issue.state, "open");
  assert.deepEqual(valid.labels(), []);
});

test("reopen grants grace period to author and sweep closes expired grace issues", async () => {
  const f = fixture({ eventName: "issue_comment", action: "created", issue: { state: "closed", labels: [INVALID] } });
  await reopen(f);
  assert.equal(f.issue.state, "open");
  assert.ok(f.labels().includes(GRACE));

  const expired = fixture({
    eventName: "schedule",
    issue: { state: "open", labels: [INVALID, GRACE], updated_at: "2020-01-01T00:00:00Z" },
    comments: ["<!-- meetily-template-grace:expires=2020-01-02T00:00:00Z -->"],
  });
  await sweep(expired);
  assert.equal(expired.issue.state, "closed");
  assert.ok(!expired.labels().includes(GRACE));
});
