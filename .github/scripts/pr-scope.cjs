'use strict';

const fs = require('node:fs');

const DOC_AND_META_FILES = new Set([
  '.github/scripts/issue-template.js',
  '.github/scripts/issue-workflows.js',
  '.github/scripts/issue-workflows.test.cjs',
  '.github/workflows/issue-enforce.yml',
  '.github/workflows/issue-grace.yml',
]);

// Embedded in the Rust build by include_str!, so it needs the Rust tests.
const SPEAKER_COLORS = 'frontend/src/lib/speaker-colors.json';

function isDocOrMeta(filePath) {
  if (DOC_AND_META_FILES.has(filePath)) return true;
  if (/^LICENSE(?:-.+)?$/i.test(filePath)) return true;
  if (filePath.startsWith('docs/')) return true;
  if (filePath.startsWith('.github/ISSUE_TEMPLATE/')) return true;
  if (/\.md$/i.test(filePath)) {
    return !filePath.includes('/') || filePath.startsWith('.github/') || /^[^/]+\/README\.md$/i.test(filePath);
  }
  return false;
}

function isFrontendOnly(filePath) {
  return (
    filePath.startsWith('frontend/') &&
    !filePath.startsWith('frontend/src-tauri/') &&
    filePath !== SPEAKER_COLORS
  );
}

/**
 * Conservatively classifies changed repository paths into 'docs', 'frontend', or 'all'.
 * Any empty list or unrecognized path fails open with 'all'.
 */
function classifyChangedFiles(files) {
  const paths = (files || []).filter((p) => typeof p === 'string' && p.length > 0);
  if (paths.length === 0) return 'all';

  let sawFrontend = false;
  for (const file of paths) {
    if (isDocOrMeta(file)) continue;
    if (isFrontendOnly(file)) {
      sawFrontend = true;
      continue;
    }
    return 'all';
  }
  return sawFrontend ? 'frontend' : 'docs';
}

if (require.main === module) {
  const raw = fs.readFileSync(0, 'utf8');
  process.stdout.write(`${classifyChangedFiles(raw.split('\0'))}\n`);
}

module.exports = { classifyChangedFiles };
