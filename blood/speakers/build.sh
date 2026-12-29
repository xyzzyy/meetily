#!/bin/sh
# Builds the speaker program for Apple Silicon: speakers/build.sh OUTPUT
# It finds who speaks when in a recording, with FluidAudio 0.18.7 (Apache 2.0) on the Neural Engine.
# SwiftPM downloads FluidAudio from GitHub at the Git revision in Package.resolved, and at no other.
# A copy of `diarization-sidecar` from the Rust app.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: speakers/build.sh OUTPUT}
[ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || { echo "The speaker program needs an Apple Silicon Mac." >&2; exit 1; }
# Swift compiles with the clang of the selected developer folder. The libc++ headers must come from
# the SDK of that same folder, or FluidAudio's C++ doesn't build.
sdk=${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path 2>/dev/null || echo /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk)}
cxx="$sdk/usr/include/c++/v1"
scratch=${SPEAKERS_BUILD:-$here/.build}
SDKROOT=$sdk CPLUS_INCLUDE_PATH=$cxx MACOSX_DEPLOYMENT_TARGET=14.4 \
CLANG_MODULE_CACHE_PATH="$scratch/clang-cache" SWIFT_MODULECACHE_PATH="$scratch/swift-cache" \
swift build -c release --only-use-versions-from-resolved-file --package-path "$here" --scratch-path "$scratch" --product meetily-diarization \
    -Xcxx -isystem -Xcxx "$cxx" -Xswiftc -strict-concurrency=minimal -Xswiftc -swift-version -Xswiftc 5 -Xswiftc -enable-bare-slash-regex
mkdir -p "$(dirname "$out")"
cp "$scratch/release/meetily-diarization" "$out"
chmod 755 "$out"
codesign --force --sign - "$out"
