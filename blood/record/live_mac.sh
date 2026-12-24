#!/bin/bash
# Records made-up sound on a Mac and checks the result: record/live_mac.sh [SECONDS]
#
# `afplay` plays a tone, and the recording taps only that process, which the tap keeps from the
# speakers. No microphone is offered, so the room is never heard. The sound starts after some
# silence, which gives the recording time to start. Needs ffmpeg and python3. The first run makes
# macOS ask whether the app that runs this may record system audio.
set -euo pipefail
cd "$(dirname "$0")/.."
seconds="${1:-12}"
dir="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$dir"' EXIT

python3 record/live_check.py sounds "$dir"
ffmpeg -nostdin -v error -f lavfi -i anullsrc=r=48000:cl=mono -t 15 -f f32le "$dir/quiet.f32"
cat "$dir/quiet.f32" "$dir/system.f32" > "$dir/played.f32"
ffmpeg -nostdin -v error -f f32le -ar 48000 -ac 1 -i "$dir/played.f32" "$dir/played.wav"

# Built before the sound starts.
blood test record -k "record from the sound server" >/dev/null
afplay "$dir/played.wav" &
player=$!
sleep 1
export MEETILY_TAP_ONLY="$player" MEETILY_LIVE="$dir/recordings" MEETILY_SECONDS="$seconds" BLOOD_NO_VERDICT_CACHE=1
blood test record -k "record from the sound server" --format=tty --show-output
python3 record/live_check.py check "$dir" steady "$seconds"
if [ -n "${KEEP:-}" ]; then cp -r "$dir/recordings" "$KEEP"; fi
