#!/usr/bin/env node
/**
 * Auto-detect GPU capabilities and set appropriate features
 * Used by npm scripts to automatically enable hardware acceleration
 */

const { execSync } = require('child_process');
const os = require('os');

function commandExists(cmd) {
  try {
    execSync(`${os.platform() === 'win32' ? 'where' : 'which'} ${cmd}`, { stdio: 'ignore' });
    return true;
  } catch {
    return false;
  }
}

// Logs go to stderr: callers read the feature from stdout.
function detectGPU() {
  const platform = os.platform();

  // macOS: Metal is always available, check for Apple Silicon for CoreML
  if (platform === 'darwin') {
    const arch = os.arch();
    if (arch === 'arm64') {
      console.error('🍎 Apple Silicon detected - using Metal + CoreML');
      return 'coreml'; // CoreML includes Metal
    } else {
      console.error('🍎 macOS Intel detected - using Metal');
      return 'metal';
    }
  }

  // Windows/Linux: Check for GPUs
  if (platform === 'win32' || platform === 'linux') {
    // Check for NVIDIA GPU
    if (commandExists('nvidia-smi')) {
      const cudaPath = process.env.CUDA_PATH;
      if (cudaPath || commandExists('nvcc')) {
        console.error('🟢 NVIDIA GPU detected with CUDA - using CUDA acceleration');
        return 'cuda';
      } else {
        console.error('⚠️  NVIDIA GPU detected but CUDA not installed - falling back to CPU');
        return null;
      }
    }

    // Check for AMD GPU (Linux only)
    if (platform === 'linux' && commandExists('rocm-smi')) {
      const rocmPath = process.env.ROCM_PATH;
      if (rocmPath || commandExists('hipcc')) {
        console.error('🔴 AMD GPU detected with ROCm - using HIPBlas acceleration');
        return 'hipblas';
      } else {
        console.error('⚠️  AMD GPU detected but ROCm not installed - falling back to CPU');
        return null;
      }
    }

    // Check for Vulkan
    if (commandExists('vulkaninfo') || (platform === 'win32' && require('fs').existsSync('C:\\VulkanSDK'))) {
      if (process.env.VULKAN_SDK) {
        console.error('🔵 Vulkan detected - using Vulkan acceleration');
        return 'vulkan';
      } else {
        console.error('⚠️  Vulkan detected but the VULKAN_SDK environment variable is not set - falling back to CPU');
        return null;
      }
    }

    // Check if OpenBLAS is available
    if (process.env.BLAS_INCLUDE_DIRS) {
      console.error('📊 OpenBLAS detected - using CPU with BLAS optimization');
      return 'openblas';
    }
  }

  console.error('💻 No GPU acceleration available - using CPU-only mode');
  return null;
}

const feature = detectGPU();

// Only write the feature to stdout (no newline, no extra text)
if (feature) {
  process.stdout.write(feature);
}
