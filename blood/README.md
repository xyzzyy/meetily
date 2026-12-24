# Meetily in Blood

A native rewrite of Meetily in [Blood](https://github.com/anomalyco/blood) 0.0.22, with no Tauri or webview. It runs on Windows (x86-64) and Linux (x86-64), not on macOS yet. The app in `frontend/` is still the one that is released.

| Package | Holds |
| --- | --- |
| `core` | Live-audio processing (filters, loudness, mixing, resampling) and summary text processing |
| `store` | The meetings database, in the Rust app's format, and bringing over what that app has |
| `local` | Downloading models and engines, and running the engines as private local servers |
| `speech` | Finding speech in the sound: the Silero network, and cutting what is said into pieces |
| `voices` | Telling voices apart, and recognizing the ones that have a name: the CAM++ network |
| `transcribe` | Cohere Transcribe 2, Parakeet, Whisper and FUN-ASR |
| `record` | Recording the microphone and system audio, and saving them with their transcript |
| `files` | Importing audio and video files, and transcribing a meeting again |
| `summarize` | Reports from templates, by a model on this computer or by Ollama, Claude, OpenAI, Groq, OpenRouter or a compatible service |
| `desktop` | The tray, notifications, the theme, dropped files, and running only once |
| `app` | The window |

## Building

```bash
blood check && blood test core store local speech voices transcribe record files summarize desktop   # from this folder
app/windows.ps1 [-Installer]           # Windows: build/windows/meetily.exe with what it needs, and a setup program
app/linux.sh CHECKOUT build meetily    # Linux: see the script for why it needs a Blood checkout
app/linux-package.sh meetily FOLDER    # Linux: a .deb, and an AppImage if there is linuxdeploy
app/linux.sh CHECKOUT test             # tests the window. On Windows: blood test app
core/bench/run.sh                      # Blood against the shipped Rust
./meetily [DATABASE]
```

Windows needs LLVM and the C++ build tools of Visual Studio, and NSIS 3 for the setup program. Linux needs clang, `libpulse-dev`, `libsystemd-dev` and `libxcb1-dev`. The setup program and the packages aren't signed.

## Running

Without a name, the database is `meetily-blood/meetings.sqlite` in `%APPDATA%`, `$XDG_DATA_HOME` or `~/.local/share`. Recordings, models and your own templates are beside it. The first start offers to copy everything from the Rust app, which keeps its own.

The app runs `ffmpeg` to save and read sound, and `curl` and `tar` to download. Windows comes with the last two. Linux needs PulseAudio or PipeWire, and `zenity` or `kdialog` for choosing files.

- **Transcription** runs in [CrispASR](https://github.com/CrispStrobe/CrispASR), the engine that the Rust app has for Cohere. On Windows with a graphics card of 3 GB or more it runs on the card. On Linux it uses the processor.
- **Reports** on this computer run in [llama.cpp](https://github.com/ggml-org/llama.cpp), on a graphics card if there is one. API keys are in the database, unencrypted, as in the Rust app.
- The Parakeet models are CC-BY-4.0, CAM++ is Apache-2.0, and FUN-ASR has its own model license.

## Different from the Rust app

- macOS is missing, and with it what the Rust app has only there: Nemotron 3.5, and the analysis that divides a line between several speakers.
- The recording is encoded in one go, so its sound doesn't fall behind the transcript ([#193](https://github.com/xyzzyy/meetily/issues/193)).

## Tests with real models

These run only when the variables are set. `MEETILY_MODELS` is a folder like `models/speech` with everything downloaded, `MEETILY_CARD` picks the engine for graphics cards on Windows, and sound is raw 16 kHz mono `f32`.

```bash
# Times speech detection and prints the pieces. speech/rust_baseline takes the same file as its argument.
MEETILY_SOUND=FILE blood test speech -k "measure a long" --release --show-output | grep ^piece > PIECES
MEETILY_SOUND=FILE MEETILY_PIECES=PIECES MEETILY_MODELS=.../speech MEETILY_MODEL=ID blood test transcribe -k "live:" --release --show-output --timeout 600
# Times an import. With MEETILY_SPEAKERS, a folder like models/speakers, it tells speakers apart too.
MEETILY_FILE=FILE MEETILY_MODELS=.../speech blood test files -k "live:" --release --show-output --timeout 600
# A line of the transcript is: start, tab, end, tab, text.
MEETILY_TRANSCRIPT=FILE MEETILY_MODELS=.../summary blood test summarize -k "live:" --show-output --timeout 1200
# Times the window with a database, and saves pictures of it.
MEETILY_DB=FILE MEETILY_PICTURES=FOLDER blood test app -k "measure a database" --release --show-output
```

Blood is a pre-alpha and its SQLite engine is new. Open a copy of a database you care about, not the original. While the app is open on Windows, other programs can't read its database.
