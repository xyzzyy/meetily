#!/bin/bash
# Records made-up sound on a Mac and checks the result: record/live_mac.sh [SECONDS]
#
# `afplay` plays a tone, and the recording taps only that process, which the tap keeps from the
# speakers. No microphone is offered, so the room is never heard. The tone starts after 3 s of silence.
# It fails when the recording is silent, as it is when macOS doesn't let the app that runs this record
# system audio. The first run makes macOS ask for that. Needs ffmpeg and python3.
set -euo pipefail
cd "$(dirname "$0")/.."
seconds="${1:-12}"
dir="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$dir"' EXIT

python3 record/live_check.py sounds "$dir"
ffmpeg -nostdin -v error -f lavfi -i anullsrc=r=48000:cl=mono -t 3 -f f32le "$dir/quiet.f32"
cat "$dir/quiet.f32" "$dir/system.f32" > "$dir/played.f32"
ffmpeg -nostdin -v error -f f32le -ar 48000 -ac 1 -i "$dir/played.f32" "$dir/played.wav"

# Built before the sound starts.
blood test record -k "record from the sound server" >/dev/null
afplay "$dir/played.wav" &
player=$!
sleep 1
export MEETILY_TAP_ONLY="$player" MEETILY_LIVE="$dir/recordings" MEETILY_SECONDS="$seconds" BLOOD_NO_VERDICT_CACHE=1
blood test record -k "record from the sound server" --format=tty --show-output
python3 record/live_check.py check "$dir" tap "$seconds"
if [ -n "${KEEP:-}" ]; then cp -r "$dir/recordings" "$KEEP"; fi
