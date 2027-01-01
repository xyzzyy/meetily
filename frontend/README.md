# Meetily - Frontend

The Meetily desktop app: a Next.js interface and a Rust/Tauri core that handles audio capture, transcription, storage and native integrations.

- [Building from Source](../docs/BUILDING.md): prerequisites, installation and platform setup
- [GPU Acceleration](../docs/GPU_ACCELERATION.md)
- [Architecture](../docs/architecture.md)
- [Contributing](../CONTRIBUTING.md)

## Project Structure

```
/frontend
├── src/                   # Next.js frontend code
├── src-tauri/             # Rust backend for Tauri
├── public/                # Static assets
└── package.json           # Project dependencies
```

## Commands

```bash
pnpm install --frozen-lockfile   # Install the committed dependency set
pnpm run tauri:dev               # Run the desktop app in development mode
pnpm run tauri:build             # Build the desktop app for production
pnpm run dev                     # Run only the interface, without native features
```

The desktop app does the transcription itself. It needs no separate FastAPI service, Docker backend or whisper-server process.

## Release Tests and Benchmarks

The PR build checks also open saved meetings in the production frontend with Chromium and WebKit. These tests use test data at the desktop command boundary. They use the real meeting page, summary editor, and timestamp extension. They check that highlights keep visible rows in place and that later-page references scroll only the transcript pane. They fail on page errors and console errors.

Run the same check from this directory:

```bash
pnpm exec playwright install chromium webkit
pnpm build
pnpm test:release
```

To compare model download notices with the base branch, run:

```bash
bun scripts/benchmark-download-notices.tsx --base=origin/main --out=/tmp/download-notices.json
```

The benchmark runs the real React hooks with a test clock and a mocked desktop boundary. It records notice update counts, idle polling, and recovery when a completion event is lost. Its timings exclude browser layout, native IPC, model transfers, and transcription. Add `--prior=<commit>` to compare another revision. The release tests check real notice rendering in Chromium and WebKit, with desktop replies replaced by test data.

On Linux, add `--with-deps` to the browser installation command. CI saves screenshots and traces when a release test fails.
