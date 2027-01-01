const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');

const workflow = fs.readFileSync(path.join(__dirname, '../workflows/pr-main-source.yml'), 'utf8');
const script = workflow.split('        run: |\n')[1];

for (const [ref, repo, status] of [
  ['staging', { id: 1 }, 0],
  ['feature', { id: 1 }, 1],
  ['Staging', { id: 1 }, 1],
  ['staging', { id: 2 }, 1],
  ['staging', null, 1],
]) {
  test(`main PR from ${ref} in repository ${repo?.id} exits with ${status}`, (t) => {
    const event = { repository: { id: 1 }, pull_request: { head: { ref, repo } } };
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pr-main-source-'));
    t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
    const eventPath = path.join(dir, 'event.json');
    fs.writeFileSync(eventPath, JSON.stringify(event));
    const result = spawnSync('bash', ['-ec', script], {
      env: { ...process.env, GITHUB_EVENT_PATH: eventPath },
      encoding: 'utf8',
    });
    assert.equal(result.stderr, '');
    assert.equal(result.status, status);
    if (status) assert.match(result.stdout, /::error::/);
  });
}
