const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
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
  test(`main PR from ${ref} in repository ${repo?.id} exits with ${status}`, () => {
    const event = { repository: { id: 1 }, pull_request: { head: { ref, repo } } };
    const result = spawnSync('bash', ['-ec', script], {
      env: { ...process.env, GITHUB_EVENT_PATH: '/dev/stdin' },
      input: JSON.stringify(event),
      encoding: 'utf8',
    });
    assert.equal(result.stderr, '');
    assert.equal(result.status, status);
    if (status) assert.match(result.stdout, /::error::/);
  });
}
