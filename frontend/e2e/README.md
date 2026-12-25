# PR checks and normal usage

The PR workflow is `.github/workflows/pr-build.yml`. See `docs/ci.md` for jobs,
caches, runners, and when the macOS app job runs (it is skipped on pull
requests and pushes to `staging`). The macOS app job uses
`ditto -c -k --keepParent` and `ditto -x -k` to keep permissions, symlinks, and
the ad-hoc signature, runs `cargo tauri build --bundles app`, and skips the DMG.

`normal-usage.spec.ts` is one session, run in Chromium and WebKit. It starts on
Home with setup complete. It starts a recording, receives a live transcript,
pauses and resumes, stops and saves, generates a summary, follows a transcript
reference, edits and saves notes, renames and reloads the meeting, searches its
transcript, and deletes it. The fixture retains saved data across page reloads.
Unexpected IPC commands, page errors, and console errors fail the test.

The browser tests use the production static export. Only the Tauri IPC boundary
is replaced. React, navigation, recording state, transcript buffering, IndexedDB,
and the note editor run as built. Fixture code is in `e2e/`, outside the app's
imports. It provides fixed device, transcript, storage, and model responses.
It does not test native capture, transcription or summary models, SQLite, or
external providers.

The native check downloads the unchanged release `.app`, verifies its signature,
and uses XCTest to launch it. It checks for an app window and the real setup
button, clicks **Get Started**, and checks that **Setup Overview** loads. This
checks the bundled WKWebView page and its response to user input. No app test
hook, beta flag, mock IPC, permission bypass, or alternate build feature is used.
On failure, XCTest results, logs, and the accessibility tree are saved as a CI artifact.

Hosted runners have no audio devices or microphone/screen-recording permission.
The native check stops before model downloads and permission requests. It does
not test a full native recording session, import, audio playback, real model
execution, or device changes. Colors, spacing, and other visual judgment stay
manual. The browser session cannot replace those native checks.

Run browser checks from `frontend`:

```sh
npx pnpm@9.15.9 install --frozen-lockfile
npx pnpm@9.15.9 build
npx pnpm@9.15.9 exec playwright install chromium webkit
npx pnpm@9.15.9 test:release
```

The native shell script runs only on a disposable GitHub Actions arm64 runner.
It requires a fresh app data directory. It does not delete existing app data.
The XCTest project can be compiled locally with `xcodegen` and
`xcodebuild build-for-testing`; local native execution is not required.
