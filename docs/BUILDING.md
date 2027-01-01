# Building Meetily from Source

This guide explains source builds on each supported platform. Start with the build notes below, then use the platform instructions that match your machine.

## Build Notes

Install the committed frontend dependencies before building:

```bash
npm install -g pnpm@9.15.9
cd frontend
pnpm install --frozen-lockfile
```

Frozen installation keeps the lockfile and installed dependency set aligned. When intentionally changing dependencies, update and commit `pnpm-lock.yaml`.

- **Linux:** Meetily is built from source; choose acceleration for the environment where you build.
- **Windows packages:** Distribution builds use Vulkan-enabled Whisper and require an AVX2-capable x64 CPU. AVX-512 is not required.
- **CUDA:** NVIDIA CUDA support requires a compatible source build and CUDA toolchain; the standard Windows installer does not select it automatically.

## Development Commands and Debugging

### Native helpers

`pnpm run tauri:dev` and `pnpm run tauri:build` build the native helpers before Tauri starts, so no manual step is needed after `pnpm install`:

- **`llama-helper`** runs the built-in summary model. [build-llama-sidecar.js](../frontend/scripts/build-llama-sidecar.js) builds it with Cargo (debug for `tauri:dev`, release for `tauri:build`) and copies it to `frontend/src-tauri/binaries/llama-helper-<target-triple>`. It uses `metal`, `cuda` or `vulkan` when the GPU detection or `TAURI_GPU_FEATURE` picks one of them, Metal for `coreml`, and the CPU for any other choice. It builds without OpenSSL, which the helper does not use. Later runs rebuild only what changed.
- **Speaker recognition** (Apple Silicon) and **FunASR** helpers are built by [build-diarization-sidecar.js](../frontend/scripts/build-diarization-sidecar.js) and [build-funasr-sidecar.js](../frontend/scripts/build-funasr-sidecar.js).

When `CI` is set, a `llama-helper` binary that the workflow already staged is kept.

Run application commands from `frontend/` with dependencies installed:

| Command | Purpose |
| --- | --- |
| `pnpm run dev` | Next.js UI development server at `http://localhost:3118`; native Tauri behavior requires the desktop app |
| `pnpm run tauri:dev` | Full Tauri development app with build-time acceleration detection |
| `pnpm run tauri:build` | Desktop production build |
| `pnpm run tauri:dev:cpu` | Development app without an explicit GPU feature flag |
| `pnpm run tauri:dev:metal` | Development app with Metal |
| `pnpm run tauri:dev:cuda` | Development app with CUDA |
| `pnpm run tauri:dev:vulkan` | Development app with Vulkan |

The feature-specific commands require a compatible platform and toolchain. The maintained command definitions are in [package.json](../frontend/package.json); see the [GPU acceleration guide](GPU_ACCELERATION.md) for setup.

Development builds already log `app_lib` at Debug level, normally to both the terminal and `logs-dev/` below the app data directory. No environment variable is needed for `pnpm run tauri:dev`.

Release builds normally log `app_lib` at Info level under `logs/`. To enable Debug logging, launch the installed executable with `MEETILY_DEBUG_LOG=1` on macOS/Linux. In Windows PowerShell, set `$env:MEETILY_DEBUG_LOG="1"` before launching the installed executable. This does not restore Trace messages compiled out of release builds.

| Platform | App data directory |
| --- | --- |
| Linux | `${XDG_DATA_HOME:-$HOME/.local/share}/com.meetily.ai.branch` |
| macOS | `~/Library/Application Support/com.meetily.ai.branch` |
| Windows | `%APPDATA%\com.meetily.ai.branch` |

Official Meetily uses `com.meetily.ai` instead. Do not edit or delete that folder when you work on this fork.

Append `logs-dev/` for development builds or `logs/` for release builds. If the persistent log path is unavailable or unwritable, logging may fall back to a stream, so log files are not guaranteed.

`RUST_LOG` does not control Meetily's configured application logger; build tools or dependencies may handle it separately.

Inspect the terminal's Rust logs and the desktop app's developer tools when diagnosing frontend/native interaction. For audio problems, inspect the pipeline and transcription-worker summaries for dropped samples, speech-segment statistics, queue depth, and failures. Use synthetic audio and redact sensitive data before sharing diagnostics.

The `clean_run.sh` and `clean_build.sh` scripts delete the frontend dependencies and generated output, then reinstall and rebuild. Prefer the commands above when you do not need a clean rebuild.

## Building on Linux

See [Building on Linux](building_in_linux.md) for the dependencies, GPU setup, audio devices and troubleshooting.

<details>
<summary>macOS</summary>

## 🍎 Building on macOS

On macOS, the build process is simplified as GPU acceleration (Metal) is enabled by default.

### 1. Install Dependencies

```bash
# Install the Xcode Command Line Tools and Rust
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Install Homebrew (if not already installed)
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"

# Install required tools
brew install cmake node
npm install -g pnpm@9.15.9
```

### 2. Build and Run

```bash
# Development mode (with hot reload)
pnpm tauri:dev

# Production build
pnpm tauri:build
```

The application will be built with Metal GPU acceleration automatically.

</details>

<details>
<summary>Windows</summary>

## 🪟 Building on Windows

### 1. Install Dependencies

- **Node.js:** Download and install from [nodejs.org](https://nodejs.org/).
- **Rust:** Install from [rust-lang.org](https://www.rust-lang.org/tools/install).
- **pnpm:** Install version 9.15.9 with `npm install -g pnpm@9.15.9`.
- **Visual Studio Build Tools:** Install the "Desktop development with C++" workload from the Visual Studio Installer.
- **CMake:** Download and install from [cmake.org](https://cmake.org/download/).
- **LLVM:** Install from the [LLVM releases](https://github.com/llvm/llvm-project/releases) or with `winget install LLVM.LLVM`. The Whisper bindings need its `libclang.dll`. If LLVM is not in `C:\Program Files\LLVM`, set `LIBCLANG_PATH` to its `bin` folder.

### 2. Build and Run

```powershell
pnpm install --frozen-lockfile
```

```powershell
# Development mode (with hot reload)
pnpm tauri:dev

# Production build
pnpm tauri:build
```

These commands use the GPU when its SDK is installed and the CPU otherwise; see the [GPU Acceleration Guide](GPU_ACCELERATION.md). `dev-gpu.bat` and `build-gpu.bat` run the same commands after setting up the Visual Studio environment.

### Windows Distribution Builds

The commands above create a local source build. Use the production Windows build workflow for an installer intended for other computers: it enables Vulkan. Rust targets `x86-64-v2`; native Whisper retains AVX2 with host-native specialization and AVX-512 disabled.

The distribution workflows (`build.yml`, `build-windows.yml`, and `build-devtest.yml`) set `CMAKE_PROJECT_INCLUDE` to `.github/force-portable-ggml.cmake`, which forces `GGML_NATIVE=OFF`, and use `RUSTFLAGS=-C target-cpu=x86-64-v2`. The hook configures Whisper's native C/C++ build; Rust flags do not. `WHISPER_NATIVE=OFF` and plain `GGML_*` variables are not replacements.

</details>
