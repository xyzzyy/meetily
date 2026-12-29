# Meetily in Blood

A native rewrite of Meetily in [Blood](https://github.com/anomalyco/blood) 0.0.22, with no Tauri or webview. It runs on Windows (x86-64), Linux (x86-64) and macOS 15 or later on Apple Silicon. The app in `frontend/` is still the one that is released.

| Package | Holds |
| --- | --- |
| `core` | Live-audio processing (filters, loudness, mixing, resampling) and summary text processing |
| `store` | The meetings database, in the Rust app's format, and bringing over what that app has |
| `local` | Downloading models and engines, and running the engines as private local servers |
| `speech` | Finding speech in the sound: the Silero network, and cutting what is said into pieces |
| `voices` | Telling voices apart, and recognizing the ones that have a name: the CAM++ network |
| `transcribe` | Cohere Transcribe 2, Parakeet, Whisper, FUN-ASR and, on macOS, Nemotron 3.5 |
| `record` | Recording the microphone and system audio, and saving them with their transcript |
| `files` | Importing audio and video files, transcribing a meeting again, and dividing its lines between speakers |
| `summarize` | Reports from templates, by a model on this computer or by Ollama, Claude, OpenAI, Groq, OpenRouter or a compatible service |
| `desktop` | The tray, notifications, the theme, dropped files, and running only once |
| `app` | The window |
| `speakers` | The Swift program of the Rust app that finds who speaks when, on macOS |

## Building

```bash
blood check && blood test core store local speech voices transcribe record files summarize desktop   # from this folder
app/windows.ps1 [-Installer]           # Windows: build/windows/meetily.exe with what it needs, and a setup program
app/linux.sh CHECKOUT build meetily    # Linux: see the script for why it needs a Blood checkout
app/linux-package.sh meetily FOLDER    # Linux: a .deb, and an AppImage if there is linuxdeploy
app/linux.sh CHECKOUT test             # tests the window. On Windows and macOS: blood test app
blood build --release meetily.app.main -o meetily   # macOS, from a copy of this folder
app/mac-package.sh meetily FOLDER      # macOS: "Meetily Blood.app" with FFmpeg and the speaker program, and a .dmg
record/live_mac.sh                     # macOS: records a tone that afplay plays, and fails when it isn't heard
record/test_mac.sh                     # macOS: tests how the recording keeps its place when sound is lost
core/bench/run.sh                      # Blood against the shipped Rust
./meetily [DATABASE]                   # --help says more
```

Windows needs LLVM and the C++ build tools of Visual Studio, and NSIS 3 for the setup program. Linux needs clang, `libpulse-dev`, `libsystemd-dev` and `libxcb1-dev`. macOS needs the Xcode Command Line Tools 16.3 or later. The setup program and the packages aren't signed, and the Mac app is signed only for the computer that built it and isn't notarized.

Everything that the build, the tests, the benchmarks and the packages need is in this folder: the icons are in `app/icons`, and the speech benchmark compiles copies of two files of the Rust app. `core/bench/extract_rust.sh RUST_SRC` copies the functions that `core/bench` times from a checkout of the Rust app again. Packing for the Mac downloads two things. FFmpeg comes from [Zackriya-Solutions/ffmpeg-binaries](https://github.com/Zackriya-Solutions/ffmpeg-binaries), with its address and SHA-256 in `app/mac-package.sh`. FluidAudio, for the speaker program, comes from GitHub as source: SwiftPM takes the Git revision that `speakers/Package.resolved` pins, and no other.

## Running

Without a name, the database is `meetily-blood/meetings.sqlite` in `%APPDATA%`, `~/Library/Application Support`, `$XDG_DATA_HOME` or `~/.local/share`. Recordings, models and your own templates are beside it, and so is `logs/meetily.log`, which says what the app did but never what was said. New recordings can go to another folder, which the settings ask for. The first start offers to copy everything from the Rust app, which keeps its own.

The app runs `ffmpeg` to save and read sound, and `curl` and `tar` to download. Windows and macOS come with the last two, and the Mac app has its own FFmpeg. Linux needs PulseAudio or PipeWire, and `zenity` or `kdialog` for choosing files.

On macOS the app asks for the microphone, and for the sound of other apps, which it records with a Core Audio tap (macOS 14.2 or later), when the first recording starts. When either isn't allowed, the window says so during the recording and has a button that opens the right page of System Settings. macOS gives an app that may not record other apps silence and no error, so Meetily goes by whether another app plays while nothing is heard. The sound comes from the default output device, or only from the one that is chosen in the settings. Its icon is in the menu bar. Closing the window leaves the app there, and Quit ends it, after asking when a recording runs. Notifications come from the Notification Center when the app is opened as `Meetily Blood.app`.

- **Transcription** runs in [CrispASR](https://github.com/CrispStrobe/CrispASR), the engine that the Rust app has for Cohere. On Windows with a graphics card of 3 GB or more it runs on the card. On macOS it runs on the graphics through Metal. On Linux it uses the processor.
- **Nemotron 3.5 Transcribe**, on macOS only as in the Rust app, runs in NVIDIA's [NeMo-Speech.cpp](https://github.com/NVIDIA/NeMo-Speech.cpp) 0.3.0 through Metal. It downloads the same files as the Rust app: the engine, the shared encoder and one of the two decoders, 15 or 21 GB in all, and needs 24 or 32 GB of memory. It hears at most a minute at a time, cut where it is quiet, as in the Rust app.
- **Speakers**: with "tell speakers apart" on, an import or a new transcript on macOS first runs the speaker program, which finds who speaks when with FluidAudio's offline diarizer and downloads its models (21 MB) the first time. The settings have two Nemotron models and Pyannote's own preset for that as well. A finished recording is refined in the same way, before it is summarized, unless that is turned off. Every word then goes to the turn that it overlaps most, and lines end where the speaker changes, at pauses and at the ends of sentences. CAM++ gives each speaker a voice print, to find remembered voices. Without the program, as on Windows and Linux, each piece of speech gets its speaker from CAM++ alone. During a recording it is always CAM++.
  - A meeting that has speakers already, such as one that was just recorded, is divided again too: by "transcribe again", by the automatic new transcript after a recording, and by "tell speakers apart", which on macOS writes a new transcript when there is a model for transcription. The speakers that CAM++ gave it are replaced. Someone whom you named keeps the name, as the new speaker whose voice is recognized or who talks at the same times, and lines that you corrected stay with whom you gave them to.
  - When the program isn't there or fails, a new transcript keeps the speakers from before by the times at which they spoke. "Tell speakers apart" then goes by CAM++.
  - FFmpeg first turns the file into temporary WAV files for the program, so every kind of file that can be imported works.
- **Reports** on this computer run in [llama.cpp](https://github.com/ggml-org/llama.cpp), on a graphics card if there is one, and through Metal on macOS. API keys are in the database, unencrypted, as in the Rust app.
- The Parakeet models are CC-BY-4.0, CAM++ is Apache-2.0, and FUN-ASR has its own model license.

In the window, the button beside the search folds the sidebar away, and the line between the transcript and the summary moves with the mouse or, when it has the keys, with the left and right arrows. A double click puts it back in the middle. The database remembers both. Tab reaches the meetings, the speaker names and the settings too, Escape closes a dialog or ends the picking of lines, and Alt+Enter in the summary's editor shows the line of the transcript for the time that the caret is in or beside, like `[12:05]`. Links in a summary open in the browser, and only `http` and `https` addresses are links.

## Different from the Rust app

- With Nemotron, speakers come from the speaker program too, not from Nemotron's own turns.
- A word between two turns goes to the nearer one when it is less than a second away, instead of staying without a speaker.
- The recording is encoded in one go, so its sound doesn't fall behind the transcript ([#193](https://github.com/xyzzyy/meetily/issues/193)).

## Tests with real models

These run only when the variables are set. `MEETILY_MODELS` is a folder like `models/speech` with everything downloaded, `MEETILY_CARD` picks the engine for graphics cards on Windows, and sound is raw 16 kHz mono `f32`.

```bash
# Times speech detection and prints the pieces. speech/rust_baseline takes the same file as its argument.
MEETILY_SOUND=FILE blood test speech -k "measure a long" --release --show-output | grep ^piece > PIECES
MEETILY_SOUND=FILE MEETILY_PIECES=PIECES MEETILY_MODELS=.../speech MEETILY_MODEL=ID [MEETILY_LANGUAGE=CODE] blood test transcribe -k "live: transcribe" --release --show-output --timeout 600
# Downloads a model with its engine and the files that it shares.
MEETILY_MODELS=.../speech MEETILY_INSTALL=ID blood test transcribe -k "live: install" --show-output --timeout 1800
# Times an import. With MEETILY_SPEAKERS set, it tells speakers apart too, with CAM++ in MEETILY_MODELS/speakers and,
# on macOS, the speaker program that MEETILY_SPEAKER_PROGRAM names.
MEETILY_FILE=FILE MEETILY_MODELS=.../speech blood test files -k "live:" --release --show-output --timeout 600
# A line of the transcript is: start, tab, end, tab, text.
MEETILY_TRANSCRIPT=FILE MEETILY_MODELS=.../summary blood test summarize -k "live:" --show-output --timeout 1200
# Times the window with a database, and saves pictures of it.
MEETILY_DB=FILE MEETILY_PICTURES=FOLDER blood test app -k "measure a database" --release --show-output
```

Blood is a pre-alpha and its SQLite engine is new. Open a copy of a database you care about, not the original. While the app is open on Windows, other programs can't read its database.
