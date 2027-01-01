#!/bin/bash
# Builds the production app on macOS and Linux.
# The package script detects the GPU, sets the CUDA flags and builds the native
# helpers. Set TAURI_GPU_FEATURE to choose the backend yourself.
set -e

cd "$(dirname "${BASH_SOURCE[0]}")"

# Bundling the AppImage fails when linuxdeploy strips the libraries.
export NO_STRIP=true

if command -v pnpm >/dev/null 2>&1; then
  exec pnpm run tauri:build
fi
exec npm run tauri:build
