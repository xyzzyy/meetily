#!/usr/bin/env node

// Builds llama-helper, the sidecar that runs the built-in summary model, and
// stages it where Tauri expects it. Tauri runs this before `tauri dev`
// (debug) and `tauri build` (--release), so a fresh clone needs no manual step.
// Cargo rebuilds only what changed, so later runs take a few seconds.

const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');

const frontendDir = path.resolve(__dirname, '..');
const repositoryRoot = path.resolve(frontendDir, '..');
const release = process.argv.includes('--release');

function rustHost() {
  const version = execFileSync('rustc', ['-vV'], { encoding: 'utf8' });
  const host = version.match(/^host:\s*(.+)$/m);
  if (!host) throw new Error('Unable to determine the Rust host target');
  return host[1].trim();
}

function gpuFeature() {
  if (process.env.TAURI_GPU_FEATURE !== undefined) {
    return process.env.TAURI_GPU_FEATURE.trim();
  }
  return execFileSync(process.execPath, [path.join(__dirname, 'auto-detect-gpu.js')], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'inherit'],
  }).trim();
}

// llama-helper supports only metal, cuda and vulkan. CoreML builds of the app
// use Metal for llama.cpp. Other choices build the helper for the CPU.
const HELPER_FEATURES = { coreml: 'metal', metal: 'metal', cuda: 'cuda', vulkan: 'vulkan' };

const host = rustHost();
const target = process.env.TAURI_ENV_TARGET_TRIPLE || process.env.CARGO_BUILD_TARGET || host;
const extension = target.includes('windows') ? '.exe' : '';
const destination = path.join(
  frontendDir,
  'src-tauri',
  'binaries',
  `llama-helper-${target}${extension}`
);

// Release workflows build the helper with the features each package needs and
// stage it before tauri-action runs. Keep that binary.
if (process.env.CI && fs.existsSync(destination)) {
  console.log(`Using the staged summary model helper: ${destination}`);
  process.exit(0);
}

const rawFeature = gpuFeature();
// Windows uses the CPU for llama-helper: the Vulkan build of llama-cpp-sys-2
// has CMake race condition issues (matches .github/workflows/build.yml).
if (target.includes('windows') && rawFeature === 'vulkan') {
  console.warn(
    'Skipping Vulkan for llama-helper on Windows due to known llama-cpp-sys-2 CMake race; building for CPU.'
  );
}
const feature = target.includes('windows') && rawFeature === 'vulkan'
  ? undefined
  : HELPER_FEATURES[rawFeature];

const args = ['build', '--locked', '-p', 'llama-helper'];
if (release) args.push('--release');
if (feature) args.push('--features', feature);
if (target !== host) args.push('--target', target);

console.log(
  `Building the summary model helper (${release ? 'release' : 'debug'}, ${feature || 'CPU'})…`
);
execFileSync('cargo', args, {
  cwd: repositoryRoot,
  stdio: 'inherit',
  env: {
    ...process.env,
    // llama.cpp's bundled cpp-httplib does not compile against OpenSSL 4
    // (const X509_NAME). The helper never uses HTTPS, so build it without OpenSSL.
    CMAKE_DISABLE_FIND_PACKAGE_OpenSSL: 'TRUE',
  },
});

const targetDir = process.env.CARGO_TARGET_DIR
  ? path.resolve(repositoryRoot, process.env.CARGO_TARGET_DIR)
  : path.join(repositoryRoot, 'target');
const built = path.join(
  targetDir,
  ...(target !== host ? [target] : []),
  release ? 'release' : 'debug',
  `llama-helper${extension}`
);

// Copy only when the binary changed, so an unchanged helper keeps its timestamp.
const builtBytes = fs.readFileSync(built);
if (!fs.existsSync(destination) || !builtBytes.equals(fs.readFileSync(destination))) {
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  fs.copyFileSync(built, destination);
  fs.chmodSync(destination, 0o755);
  console.log(`Copied the summary model helper to ${destination}`);
} else {
  console.log(`The summary model helper is up to date: ${destination}`);
}
