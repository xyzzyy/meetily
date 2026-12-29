#!/bin/bash
# Tests how `sound_mac.m` keeps sound in time when some of it is lost. It uses no devices.
set -euo pipefail
cd "$(dirname "$0")"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
clang -std=c23 -fobjc-arc -Wall -Wextra -g -fsanitize=address,undefined -mmacosx-version-min=15.0 sound_mac_test.m \
    -framework AVFoundation -framework AudioToolbox -framework CoreAudio -framework Foundation -o "$dir/test"
"$dir/test"
