# GitHub Actions Workflows Overview

This document provides a quick overview of all available CI/CD workflows in this repository.

**Note:** Build and release workflows run manually (`workflow_dispatch`). These run automatically: `pr-build.yml` (pull requests, and pushes to `main` and `staging`; see [docs/ci.md](../../docs/ci.md)), `pr-template-enforce.yml` (pull request descriptions), `issue-enforce.yml` (issue events), and `issue-grace.yml` (`/reopen` comments and a nightly check of all open issues).

## Workflow Files

### 1. **build-devtest.yml** - DevTest Builds
**Purpose:** Fast builds for development and testing

**Key Features:**
- Signing OFF by default (faster builds)
- Optional signing via workflow dispatch input
- All platforms in parallel
- 14-day artifact retention

**Triggers:**
- Manual dispatch only

**Use When:**
- Regular development work
- Testing features
- Need fast feedback

---

### 2. **build-macos.yml** - macOS Standalone Builds
**Purpose:** Build and test specifically for Apple Silicon (M1/M2/M3)

**Key Features:**
- Apple Developer Certificate signing (optional)
- Notarization with Apple ID
- Signature verification
- macOS-focused optimizations

**Triggers:**
- Manual dispatch only

**Use When:**
- macOS-specific development
- Testing Metal GPU acceleration
- Verifying macOS-specific features

**Outputs:**
- `.dmg` installer
- `.app` bundle

---

### 3. **build-windows.yml** - Windows Standalone Builds
**Purpose:** Build and test specifically for Windows x64

**Key Features:**
- DigiCert KeyLocker signing (cloud HSM)
- Signs both MSI and NSIS installers
- Signature verification with PowerShell
- MSI installer validation

**Triggers:**
- Manual dispatch only

**Use When:**
- Windows-specific development
- Testing Vulkan GPU acceleration
- Verifying Windows-specific features

**Outputs:**
- `.msi` installer
- `.exe` NSIS installer

---

### 4. **build-linux.yml** - Linux Standalone Builds
**Purpose:** Build and test for Linux distributions

**Key Features:**
- Support for Ubuntu 22.04 and 24.04
- Multiple bundle formats (DEB, AppImage, RPM)
- AppImage compatibility fixes
- Package verification
- **release-clone** option builds the same DEB and AppImage as a release, with `build.yml`

**Triggers:**
- Manual dispatch only

**Use When:**
- Linux-specific development (Whisper uses OpenBLAS; choose **release-clone** to test Vulkan)
- Verifying package formats

**Outputs:**
- `.deb` package (Ubuntu/Debian)
- `.AppImage` portable
- `.rpm` package (Fedora/RHEL)

---

### 5. **build-test.yml** - Multi-Platform Test Builds
**Purpose:** Test builds across all platforms with signing

**Key Features:**
- Signing ON by default; clear **Sign the build** to run without the signing secrets
- All platforms in parallel
- Uses reusable `build.yml` workflow
- 30-day artifact retention
- Artifacts prefixed with `meetily-test-`

**Triggers:**
- Manual dispatch only

**Use When:**
- Pre-release testing
- Verifying signing infrastructure
- Testing across all platforms simultaneously

---

### 6. **build.yml** - Reusable Build Workflow
**Purpose:** Shared workflow used by other workflows

**Key Features:**
- Reusable workflow (called by others)
- Highly configurable inputs
- Used by `build-test.yml`, `release.yml`, and the **release-clone** option of `build-linux.yml`

**Not directly triggered** - used as a building block

---

### 7. **release.yml** - Production Release
**Purpose:** Create official releases with signed binaries

**Key Features:**
- Signing REQUIRED
- Creates a draft GitHub Release with generated notes
- Takes the version from `tauri.conf.json` and stops if its tag already exists
- Uploads release assets for macOS, Windows, and Linux
- Checks that each installer was uploaded once
- No updater manifest: this app has no automatic updater

**Triggers:**
- Manual dispatch only

**Use When:**
- Ready to publish a new version

**Outputs:**
- GitHub Release (draft)
- macOS: DMG installer
- Windows: MSI and NSIS installers (signed)
- Linux: DEB and AppImage packages, with `.sig` files

---

### 8. **issue-enforce.yml** and **issue-grace.yml** - Issue Template Checks

**Purpose:** Close open issues that lack the information their issue form requires, and let people reopen them. Both use `.github/scripts/issue-workflows.js`, and the rules apply to maintainers too.

**Labels:**
- `invalid-template` - closed because required information is missing. Anyone can comment `/reopen` once.
- `template-grace` - reopened; partial edits are allowed until the next nightly check. Removing the label starts a normal check.
- `invalid-template-again` - closed again after a grace period. Only a maintainer (triage access or higher) can use `/reopen`, without a limit.

A complete correction removes all three labels. Other labels stay in place.

**Triggers:**
- Open issues that are opened, reopened, or edited, or that lose `template-grace`
- `/reopen` comments on closed issues; the comment must contain only the command
- Nightly at 04:00 UTC for all open issues, or manual dispatch with an optional dry run

Closed issues get no automatic checks or label cleanup.

**Maintenance:**
- Jobs for one issue wait in a queue (`queue: max`); GitHub allows up to 100 waiting jobs and cancels new ones beyond that
- Run the tests locally with `node --test .github/scripts/issue-workflows.test.cjs`
- `actionlint` 1.7.12 does not recognize GitHub's `queue` field. Use its exact compatibility filter: `-ignore 'unexpected key "queue" for "concurrency" section'`

---

## Workflow Dependencies

```
build.yml (reusable)
    |-- build-test.yml (calls build.yml)
    |-- release.yml (calls build.yml)
    |-- build-linux.yml (release-clone option only)

Standalone (don't use build.yml):
    |-- build-macos.yml
    |-- build-windows.yml
    |-- build-linux.yml (all other options)
    |-- build-devtest.yml
```

---

## Artifact Names

- `build-devtest.yml`: `meetily-devtest-macOS-aarch64-apple-darwin-0.1.3`
- `build-test.yml`: `meetily-test-aarch64-apple-darwin` (Linux adds the runner name before the target)
- `build-macos.yml`: `meetily-macos-aarch64-release-0.1.3`

---

## Required Secrets

The signing certificate secrets are needed only for signed builds and releases. Build workflows also pass the Tauri signing key in unsigned runs, to make `.sig` files. Pull request checks and issue checks need no signing secrets.

### macOS Signing
- `APPLE_CERTIFICATE` - Developer ID certificate (base64)
- `APPLE_CERTIFICATE_PASSWORD` - Certificate password
- `APPLE_ID` - Apple ID email
- `APPLE_PASSWORD` - App-specific password
- `APPLE_TEAM_ID` - Team ID
- `KEYCHAIN_PASSWORD` - Temporary keychain password

### Windows Signing (DigiCert)
- `SM_HOST` - DigiCert host URL
- `SM_API_KEY` - API key
- `SM_CLIENT_CERT_FILE_B64` - Client cert (base64)
- `SM_CLIENT_CERT_PASSWORD` - Client cert password
- `SM_CODE_SIGNING_CERT_SHA1_HASH` - Certificate hash (`build-windows.yml` and `build-devtest.yml` only)

### Linux Release Packages
- `TAURI_SIGNING_PRIVATE_KEY` - Ed25519 private key for the `.sig` files
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` - Key password

### Application Configuration
- `MEETILY_DOODLE_URL` - Seasonal sidebar icon URL (repository variable, not a secret; unset = feature off)

---

## Troubleshooting

- **Windows MSI version error:** the version in `tauri.conf.json` must not contain a non-numeric pre-release part. Use `0.1.3`, not `0.1.3-beta`.
- **DevTest builds:** see [README_DEVTEST.md](README_DEVTEST.md).
- **GPU and CPU portability:** see [ACCELERATION_GUIDE.md](ACCELERATION_GUIDE.md).
