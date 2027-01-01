'use strict';

const fs = require('node:fs');

const DOC_AND_META_FILES = new Set([
  'AGENTS.md',
  'LICENSE',
  '.github/pull_request_template.md',
  '.github/scripts/issue-template.js',
  '.github/scripts/issue-workflows.js',
  '.github/scripts/issue-workflows.test.cjs',
  '.github/workflows/issue-enforce.yml',
  '.github/workflows/issue-grace.yml',
]);

const SIDECAR_BUILD_SCRIPTS = new Set([
  'frontend/scripts/build-diarization-sidecar.js',
  'frontend/scripts/build-funasr-sidecar.js',
  'frontend/scripts/build-llama-sidecar.js',
]);

// Files under frontend/ that affect native/Rust builds or tests (e.g. include_str! in Rust).
const FRONTEND_NATIVE_PATHS = new Set([
  ...SIDECAR_BUILD_SCRIPTS,
  'frontend/src/lib/speaker-colors.json',
]);

const NON_RUST_CI_FILES = new Set([
  '.github/force-portable-ggml.cmake',
  '.github/verify-portable-ggml.cjs',
  '.github/verify-portable-ggml.test.cjs',
  '.github/workflows/pr-template-enforce.yml',
  '.github/workflows/pr-main-check.yml',
  '.github/workflows/build.yml',
  '.github/workflows/build-devtest.yml',
  '.github/workflows/build-linux.yml',
  '.github/workflows/build-macos.yml',
  '.github/workflows/build-test.yml',
  '.github/workflows/build-windows.yml',
  '.github/workflows/release.yml',
]);

const CARGO_DEP_FILES = new Set([
  'Cargo.toml',
  'Cargo.lock',
  'frontend/src-tauri/Cargo.toml',
  'llama-helper/Cargo.toml',
  'frontend/src-tauri/build.rs',
  'frontend/src-tauri/build/ffmpeg.rs',
  'frontend/src-tauri/build/onnxruntime.rs',
  '.github/workflows/pr-build.yml',
]);

const HELPER_CACHE_FILES = new Set([
  ...SIDECAR_BUILD_SCRIPTS,
  'frontend/scripts/auto-detect-gpu.js',
  'diarization-sidecar/Package.swift',
  'diarization-sidecar/Package.resolved',
  'funasr-helper/CMakeLists.txt',
]);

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
    !filePath.startsWith('frontend/e2e/native/') &&
    !FRONTEND_NATIVE_PATHS.has(filePath)
  );
}

// Paths that do not affect `cargo test -p meetily --lib` (which stubs sidecar binaries).
function isNonRustTestPath(filePath) {
  // llama-helper/Cargo.toml is a workspace manifest; editing it affects `cargo test --locked`.
  if (filePath === 'llama-helper/Cargo.toml') return false;
  if (isDocOrMeta(filePath) || isFrontendOnly(filePath)) return true;
  if (SIDECAR_BUILD_SCRIPTS.has(filePath)) return true;
  if (NON_RUST_CI_FILES.has(filePath)) return true;
  return (
    filePath.startsWith('diarization-sidecar/') ||
    filePath.startsWith('funasr-helper/') ||
    filePath.startsWith('llama-helper/') ||
    filePath.startsWith('frontend/e2e/native/') ||
    filePath.startsWith('.github/scripts/') ||
    filePath.startsWith('.github/actions/setup-frontend/')
  );
}

function isCargoDepPath(filePath) {
  if (CARGO_DEP_FILES.has(filePath)) return true;
  return (
    filePath.startsWith('.cargo/') ||
    filePath.startsWith('.github/actions/setup-native/')
  );
}

// Inputs to the helper binary caches and release Rust cache in `macos-app`.
function isMacosAppCachePath(filePath) {
  if (isCargoDepPath(filePath) || HELPER_CACHE_FILES.has(filePath)) return true;
  return (
    filePath.startsWith('diarization-sidecar/Sources/') ||
    filePath.startsWith('funasr-helper/src/') ||
    filePath.startsWith('llama-helper/')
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

/**
 * Returns full scope metadata for pr-build.yml.
 * Empty lists or unrecognized paths fail open for rustTests.
 */
function classifyScope(files) {
  const paths = (files || []).filter((p) => typeof p === 'string' && p.length > 0);
  if (paths.length === 0) {
    return { scope: 'all', rustTests: true, cargoDeps: true, macosAppCacheDeps: true };
  }

  const scope = classifyChangedFiles(paths);
  const rustTests = paths.some((file) => !isNonRustTestPath(file));
  const cargoDeps = paths.some((file) => isCargoDepPath(file));
  const macosAppCacheDeps = paths.some((file) => isMacosAppCachePath(file));
  return { scope, rustTests, cargoDeps, macosAppCacheDeps };
}

if (require.main === module) {
  const raw = fs.readFileSync(0, 'utf8');
  const files = raw.split('\0');
  if (process.argv.includes('--github-output')) {
    const result = classifyScope(files);
    process.stdout.write(
      `scope=${result.scope}\nrust-tests=${result.rustTests}\ncargo-deps=${result.cargoDeps}\nmacos-app-cache-deps=${result.macosAppCacheDeps}\n`
    );
  } else {
    process.stdout.write(`${classifyChangedFiles(files)}\n`);
  }
}

module.exports = { classifyChangedFiles, classifyScope };
