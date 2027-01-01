# GPU Acceleration Guide

Meetily supports GPU acceleration for transcription, which can significantly improve performance. This guide provides detailed information on how to set up and configure GPU acceleration for your system.

## Supported Backends

Meetily uses the `whisper-rs` library, which supports several GPU acceleration backends:

*   **CUDA:** For NVIDIA GPUs.
*   **Metal:** For Apple Silicon and modern Intel-based Macs.
*   **Core ML:** An additional acceleration layer for Apple Silicon.
*   **Vulkan:** A cross-platform solution for modern AMD and Intel GPUs.
*   **ROCm (`hipblas`):** For AMD GPUs on Linux.
*   **OpenBLAS:** A CPU-based optimization that can provide a significant speed-up over standard CPU processing.

## Automatic GPU Detection

`pnpm run tauri:dev` and `pnpm run tauri:build` detect your GPU and enable the matching feature flag. The `dev-gpu` and `build-gpu` scripts run the same commands. The detection is handled by [auto-detect-gpu.js](../frontend/scripts/auto-detect-gpu.js).

On macOS it picks Core ML with Metal on Apple Silicon and Metal on Intel. On Windows and Linux it uses the first match:

1.  **CUDA (NVIDIA):** `nvidia-smi` is available, and `CUDA_PATH` is set or `nvcc` is available.
2.  **ROCm (AMD, Linux only):** `rocm-smi` is available, and `ROCM_PATH` is set or `hipcc` is available. This uses the `hipblas` feature.
3.  **Vulkan (AMD/Intel):** Vulkan is installed and `VULKAN_SDK` is set.
4.  **OpenBLAS (CPU):** `BLAS_INCLUDE_DIRS` is set.

If a GPU tool is found but its SDK is not, or nothing matches, the build uses the CPU only.

## Manual Configuration

Do not edit `Cargo.toml` to choose a backend. Use the package script for it, such as `pnpm run tauri:build:cuda` (all of them are in [package.json](../frontend/package.json)), or set `TAURI_GPU_FEATURE`:

```bash
TAURI_GPU_FEATURE=vulkan pnpm run tauri:build
TAURI_GPU_FEATURE=none pnpm run tauri:build    # CPU only on Windows and Linux
```

`TAURI_GPU_FEATURE` also selects the backend of the `llama-helper` summary helper, which supports Metal, CUDA and Vulkan and uses the CPU for any other choice.

## Platform-Specific Instructions

### Linux

For detailed instructions on setting up GPU acceleration on Linux, please refer to the [Linux build instructions](building_in_linux.md).

### macOS

On macOS, Metal GPU acceleration is enabled by default. No additional configuration is required.

### Windows

To enable GPU acceleration on Windows, you will need to install the appropriate toolkit for your GPU (the CUDA Toolkit for NVIDIA GPUs, or the Vulkan SDK for AMD and Intel GPUs). The build then detects it.
