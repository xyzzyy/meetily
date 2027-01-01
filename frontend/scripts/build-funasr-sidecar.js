#!/usr/bin/env node

const { copyFileSync, existsSync, mkdirSync, readFileSync } = require('fs');
const { execFileSync } = require('child_process');
const os = require('os');
const path = require('path');

const frontendDir = path.resolve(__dirname, '..');
const repositoryRoot = path.resolve(frontendDir, '..');
const sourceDir = path.join(repositoryRoot, 'funasr-helper');

function detectTarget() {
  if (process.env.TAURI_ENV_TARGET_TRIPLE) {
    return process.env.TAURI_ENV_TARGET_TRIPLE;
  }
  if (process.env.CARGO_BUILD_TARGET) {
    return process.env.CARGO_BUILD_TARGET;
  }
  const version = execFileSync('rustc', ['-vV'], { encoding: 'utf8' });
  const host = version.match(/^host:\s*(.+)$/m);
  if (!host) throw new Error('Unable to determine the Rust host target');
  return host[1].trim();
}

const target = detectTarget();
const extension = target.includes('windows') ? '.exe' : '';
const destinationDir = path.join(frontendDir, 'src-tauri', 'binaries');
const destination = path.join(
  destinationDir,
  `funasr-helper-${target}${extension}`
);

// CI stages the helper (built earlier or restored from a cache keyed on its
// source) before Tauri runs. Local runs let CMake rebuild what changed.
if (process.env.CI && existsSync(destination)) {
  console.log(`Using the staged FUN-ASR sidecar: ${destination}`);
  process.exit(0);
}

const buildDir = path.join(sourceDir, `build-${target}`);
mkdirSync(destinationDir, { recursive: true });

const configureArgs = ['-S', sourceDir, '-B', buildDir, '-DCMAKE_BUILD_TYPE=Release'];
if (process.platform === 'darwin' && process.env.MACOSX_DEPLOYMENT_TARGET) {
  configureArgs.push(`-DCMAKE_OSX_DEPLOYMENT_TARGET=${process.env.MACOSX_DEPLOYMENT_TARGET}`);
}

execFileSync('cmake', configureArgs, { stdio: 'inherit' });
execFileSync(
  'cmake',
  [
    '--build',
    buildDir,
    '--config',
    'Release',
    '--target',
    'funasr-helper',
    ...(process.env.CMAKE_BUILD_PARALLEL_LEVEL ? [] : ['--parallel', String(os.cpus().length || 4)]),
  ],
  { stdio: 'inherit' }
);

const candidates = [
  path.join(buildDir, 'bin', `funasr-helper${extension}`),
  path.join(buildDir, 'bin', 'Release', `funasr-helper${extension}`),
  path.join(buildDir, 'Release', `funasr-helper${extension}`),
];
const binary = candidates.find(existsSync);
if (!binary) {
  throw new Error(`FUN-ASR helper build succeeded but no binary was found in ${buildDir}`);
}
// Copy only when the binary changed, so an unchanged helper keeps its timestamp.
if (!existsSync(destination) || !readFileSync(binary).equals(readFileSync(destination))) {
  copyFileSync(binary, destination);
  console.log(`Copied FUN-ASR sidecar to ${destination}`);
} else {
  console.log(`FUN-ASR sidecar is up to date: ${destination}`);
}
