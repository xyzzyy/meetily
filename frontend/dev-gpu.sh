#!/bin/bash
# Runs the app in development mode on macOS and Linux.
# The package script detects the GPU, sets the CUDA flags and builds the native
# helpers. Set TAURI_GPU_FEATURE to choose the backend yourself.
set -e

cd "$(dirname "${BASH_SOURCE[0]}")"

if command -v pnpm >/dev/null 2>&1; then
  exec pnpm run tauri:dev
fi
exec npm run tauri:dev
