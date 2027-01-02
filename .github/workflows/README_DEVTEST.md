# DevTest Build Workflow

This document explains how to use the `build-devtest.yml` workflow for building and testing.

## Overview

The DevTest workflow is specifically designed for development and testing purposes. It:
- Builds for all platforms (macOS, Windows, Linux)
- Has **code signing disabled by default** to speed up builds
- Allows **optional signing** via workflow dispatch input
- Uploads artifacts for testing

## Triggering the Workflow

The workflow runs via **manual dispatch only**:

1. Go to **Actions** tab in your GitHub repository
2. Select **Build and Test - DevTest** from the left sidebar
3. Click **Run workflow** button
4. Configure options:
   - **Branch**: Select the branch to build
   - **Sign the build**: Check to enable code signing (default: unchecked)
   - **Upload build artifacts**: Check to upload artifacts (default: checked)
5. Click **Run workflow** to start

## Workflow Options

### Sign the build
- **Unchecked (default)**: Fast builds without code signing (~25-30 minutes)
- **Checked**: Full code signing for all platforms (~35-45 minutes)

### Upload build artifacts
- **Checked (default)**: Artifacts are uploaded and available for download
- **Unchecked**: Build runs but no artifacts are saved

## Build Matrix

The workflow builds for all platforms in parallel:

| Platform | Target | Output |
|----------|--------|--------|
| macOS (Apple Silicon) | aarch64-apple-darwin | DMG + App |
| Windows (x64) | x86_64-pc-windows-msvc | MSI + NSIS |
| Linux (Ubuntu 22.04) | x86_64-unknown-linux-gnu | DEB |
| Linux (Ubuntu 24.04) | x86_64-unknown-linux-gnu | AppImage + RPM |

## Code Signing Details

When signing is enabled:

### macOS
- Uses **Apple Developer Certificate** from secrets
- Performs **notarization** with Apple ID
- Signs both DMG and .app bundle
- Verifies signatures with `codesign` and `spctl`

### Windows
- Uses **DigiCert KeyLocker** (cloud HSM)
- Signs both MSI and NSIS installers
- Verifies signatures with PowerShell

### Linux
- Uses **Tauri updater signing** (Ed25519)
- Signs update manifests for auto-updater

## Build Artifacts

Artifacts are automatically uploaded and retained for **14 days**:

- **macOS**: `*.dmg`, `*.app`, `*.app.tar.gz`, `*.app.tar.gz.sig`
- **Windows**: `*.msi`, `*.msi.sig`, `*.exe`, `*.exe.sig`
- **Linux**: `*.deb`, `*.AppImage`, `*.rpm`

### Downloading Artifacts

1. Go to **Actions** tab
2. Select the completed workflow run
3. Scroll down to **Artifacts** section
4. Click on the artifact name to download

## Related Workflows

- `build-macos.yml` - macOS-specific builds with signing
- `build-windows.yml` - Windows-specific builds with signing
- `build-linux.yml` - Linux-specific builds with signing
- `build-test.yml` - All platforms with signing (pre-release)
- `release.yml` - Production release workflow
