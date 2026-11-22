# Pull request build checks

Open change PRs against `staging`. For a release, open a PR from this
repository's `staging` branch into `main`. The `Require staging for main`
check in [pr-main-source.yml](../.github/workflows/pr-main-source.yml)
compares the source branch name and repository ID. A fork's `staging`
branch fails this check. The check runs again if the PR target changes to `main`.

`.github/workflows/pr-build.yml` runs for pull requests, pushes to
`main` and `staging`, and manual requests from the Actions tab. Pushes touching
only ignored documentation or template paths (`docs/**`, `**.md`,
`.github/ISSUE_TEMPLATE/**`) skip the workflow.

The workflow splits Ubuntu checks (`ubuntu-24.04`) from native builds and tests
on pinned Apple Silicon runners (`macos-15`):

- **Ubuntu checks (`ubuntu-24.04`):** `scope` classifies changed PR and push
  paths fail-open into `scope` (`docs`, `frontend`, or `all`), `rust-tests`,
  `cargo-deps`, and `macos-app-cache-deps` (`docs` skips frontend unit tests,
  `frontend-build`, browser tests, and native jobs; `rust-tests` skips Rust
  unit tests when only docs, frontend, sidecar sources/scripts, native e2e, or
  unrelated CI files changed; errors or unrecognized paths fail open). Fast
  unit suites (`node-quick`, diarization benchmarks, FUN-ASR embedding tests,
  Swift interval tests, and per-file frontend unit tests) run alongside
  `frontend-build` (with `.next/cache`). After `frontend-build` succeeds, a
  `[chromium, webkit]` matrix runs all Playwright release specs
  (`fullyParallel`, 4 CI workers), including the normal-usage walkthrough.
  For `docs` scope, both matrix jobs still start and skip their steps, because
  the required check names include the browser.
- **Rust unit tests (Linux) (`ubuntu-24.04`):** runs `--lib` on all PRs,
  manual runs, and `staging` pushes that change Cargo/build dependencies,
  using lightweight `frontend/out` and sidecar stubs for `tauri_build` and a
  dedicated Cargo cache. The `meetily` crate is compiled at opt-level 0;
  dependencies keep release settings. Rust caches are saved only from pushes.
- **macOS app build (`macos-15`):** runs only for pull requests into `main`
  (such as `staging` into `main`), manual runs, and `main` pushes that change
  Cargo/build dependencies or native helper inputs; pull requests into
  `staging` and pushes to `staging` skip it. It restores
  content-addressed binary caches for the diarization, FUN-ASR, and Llama
  helpers (building any missed helper cleanly and running `llama-helper` unit
  tests on a Llama binary cache miss before bundling; the Llama helper is built
  with `frontend/scripts/build-llama-sidecar.js`, as in local builds), bundles
  and verifies the
  ad hoc signed release arm64 `.app` with the standalone `cargo-tauri` CLI
  (the `meetily` crate itself is compiled at opt-level 0 to save time;
  dependencies keep release settings), runs the macOS Rust unit tests (reusing
  the same runner and compiled release dependencies when Rust files changed),
  uploads `meetily-macos-arm64-app`, and runs the unpacked `.app` launch and
  setup UI test (`test-macos-app.sh`). Xcode and the Apple SDKs are already
  installed on the runner.
- **Claude review (`ubuntu-24.04`):** runs after all non-skipped build and
  test jobs pass on pull requests (skipped on pushes, `workflow_dispatch`,
  when any build/test job fails or is cancelled, or when
  `CLAUDE_CODE_OAUTH_TOKEN` is unset). It runs the official `code-review`
  plugin through `anthropics/claude-code-action@v1` on Sonnet 5.5 at medium
  effort, including its subagents. Usage counts against the Claude
  subscription whose `claude setup-token` token is stored in that secret.
  Findings are posted as inline comments by the Claude GitHub App. The plugin
  skips draft PRs, trivial PRs, and PRs Claude has already commented on.

The workspace `.cargo/config.toml` and `.github/actions/setup-native` align
`MACOSX_DEPLOYMENT_TARGET=14.2` and `SDKROOT` so Cargo fingerprints match
across repository-root and `frontend/` invocations and keep Swift and C++
headers on the active Xcode SDK. Rust cache keys include the active Xcode
release, Xcode build, and macOS SDK build identifier.

The frontend is the React and Next.js interface shown in the Tauri window.
The frontend job exports its production files to `frontend/out`. The browser
check (`browser-tests`) runs inside Microsoft's prebuilt Playwright Docker
container (`mcr.microsoft.com/playwright:vX.Y.Z-noble` with `--ipc=host`),
whose tag matches `@playwright/test` in `frontend/package.json` so OS packages
and browser binaries are already installed. The macOS job uses `frontend/out`
when it compiles the native app with Cargo's release settings.

The existing frontend tests cover model deletion commands, setup model
selection, transcription provider selection, summary state recovery,
transcript request handling, language preferences, summary parsing, and
Markdown conversion error handling. They use simulated native responses. They
do not record audio, run model inference, remove real model files, or start
the desktop app. The summary parser accepts a summary object or its JSON
encoding and rejects malformed JSON.

The diarization benchmark tests use Python's unittest runner. They cover the
scorer's speaker mapping and overlap calculations and do not call the
ElevenLabs API or read audio files.

The diarization interval tests compile the pure interval processing source
with `swiftc` and run it as a small executable. They cover overlap splitting,
speaker candidates, and interval normalization without FluidAudio, downloaded
models, or audio devices.

The Rust native tests run in `rust-tests-linux` (on `ubuntu-24.04` for all PRs)
and inside `macos-app` (on `macos-15` for `main` PRs, covering macOS-only code
such as CoreAudio) using temporary files and fixtures; none require audio
hardware or system permissions. CI does not run documentation tests: building
them compiles the crate a second time. Put checks that must run in unit tests.
The `macOS app build` job packages and verifies an ad hoc signed `.app` bundle.
The workflow does not test Windows or Linux native builds, DMG packaging,
Developer ID signing, or notarization. Use the existing manual build workflows
for those steps.

The build and test checks use a read-only GitHub token and no repository
secrets; `Claude review` reads `CLAUDE_CODE_OAUTH_TOKEN` when configured and
requests `id-token: write` to get a Claude GitHub App token, which it uses to
post review comments. They do not publish releases or install the app. Frontend
output is kept for three days so the native job can use it. A new commit
cancels an older run for the same pull request.

To run the frontend build locally, install Node.js 22, pnpm 9.15.9, and
Bun 1.3.14. Then run:

```sh
cd frontend
pnpm install --frozen-lockfile
pnpm build
```

The test step in `.github/workflows/pr-build.yml` shows how the suite is run:
each file gets its own process and uses either Bun or Node's test runner,
depending on its imports. The build guard tests run from the repository root:

```sh
node --test .github/verify-portable-ggml.test.cjs .github/verify-playwright-container.test.cjs
python3 -m unittest discover -s diarization-sidecar/Benchmarks -p 'test_*.py' -v
```

To run the diarization interval tests locally, compile the source and test
harness directly:

```sh
swiftc \
  diarization-sidecar/Sources/meetily-diarization/IntervalProcessing.swift \
  diarization-sidecar/Tests/IntervalProcessing/main.swift \
  -o /tmp/meetily-interval-tests
/tmp/meetily-interval-tests
```

To run the native tests locally, use the macOS job steps in the workflow. The
frontend output and the helper binaries must be built first. The tests then
run with:

```sh
cargo test --locked --release -p meetily --lib
CMAKE_DISABLE_FIND_PACKAGE_OpenSSL=TRUE cargo test --locked --release -p llama-helper --features metal
```
