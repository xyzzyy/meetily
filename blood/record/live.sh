#!/bin/bash
# Records made-up sound from a private sound server and checks the result: record/live.sh [steady|sync|pause|swap|loss]
# Needs pulseaudio, pactl, pacat, ffmpeg and python3. It never touches the real microphone or speakers.
set -euo pipefail
cd "$(dirname "$0")/.."
case="${1:-steady}"
seconds=12
[ "$case" = loss ] && seconds=16
dir="$(mktemp -d)"
export PULSE_SERVER="unix:$dir/pulse" PULSE_RUNTIME_PATH="$dir/run" PULSE_STATE_PATH="$dir/state" PULSE_COOKIE="$dir/cookie"
mkdir -p "$dir/run" "$dir/state"
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$dir"' EXIT

# Two silent speakers, and two microphones that hear only what is played to them.
pulseaudio -n --daemonize=no --exit-idle-time=-1 --use-pid-file=no --log-level=error ${PULSE_MODULES:+-p "$PULSE_MODULES"} \
    -L "module-native-protocol-unix socket=$dir/pulse auth-anonymous=1" \
    -L "module-null-sink sink_name=speakers rate=44100 sink_properties=device.description=Speakers" \
    -L "module-null-sink sink_name=headphones sink_properties=device.description=Headphones" \
    -L "module-null-sink sink_name=voice" -L "module-remap-source master=voice.monitor source_name=desk source_properties=device.description=Desk" \
    -L "module-null-sink sink_name=voice2" -L "module-remap-source master=voice2.monitor source_name=headset source_properties=device.description=Headset" &
for _ in $(seq 50); do pactl info >/dev/null 2>&1 && break; sleep 0.1; done
pactl set-default-sink speakers
pactl set-default-source desk

# The same clicks go to the microphone and the speakers, so any delay between them shows.
[ "$case" = sync ] && pactl load-module module-combine-sink sink_name=both slaves=voice,speakers >/dev/null && sleep 1

python3 record/live_check.py sounds "$dir"
play() { pacat --playback --device="$1" --format=float32le --rate=48000 --channels=1 --latency-msec=20 "$dir/$2.f32" & }
if [ "$case" = sync ]; then play both clicks; else play voice voice; play voice2 voice; play speakers system; play headphones system; fi

case "$case" in
    swap) (sleep 6; pactl set-default-source headset; pactl set-default-sink headphones) & ;;
    loss) (sleep 5; pactl unload-module module-remap-source; sleep 5
           pactl load-module module-remap-source master=voice2.monitor source_name=headset source_properties=device.description=Headset >/dev/null
           pactl set-default-source headset) & ;;
esac
[ "$case" = pause ] && export MEETILY_PAUSE=1
export MEETILY_LIVE="$dir/recordings" MEETILY_SECONDS="$seconds"
export BLOOD_NO_VERDICT_CACHE=1
blood test record -k "record from the sound server" --format=tty --show-output
python3 record/live_check.py check "$dir" "$case" "$seconds"
if [ -n "${KEEP:-}" ]; then cp -r "$dir/recordings" "$KEEP"; fi
