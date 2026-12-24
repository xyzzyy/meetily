#!/bin/bash
# Packs the program that `blood build --release meetily.app.main -o PROGRAM` made on a Mac with Apple
# Silicon: app/mac-package.sh PROGRAM FOLDER [FFMPEG]
#
# Makes "Meetily Blood.app" and a .dmg of it in FOLDER. The app gets a download of FFmpeg, unless
# FFMPEG names another one that needs only the system's libraries. It also gets the speaker program
# that `speakers/build.sh` builds with Xcode, unless SPEAKERS names one that is built already. The
# app is signed for this computer only, and isn't notarized, so other Macs ask before they open it
# the first time. Everything that it needs is in this folder.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
icons="$here/icons"
version="$(sed -n 's/^pub const VERSION: str = "\(.*\)"$/\1/p' "$here/app.blood")"
program="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
mkdir -p "$2"
out="$(cd "$2" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

ffmpeg="${3:-}"
if [ -z "$ffmpeg" ]; then
    # FFmpeg 8.0 for Apple Silicon, with only the system's libraries, as Zackriya Solutions builds it
    # for the original Meetily.
    url=https://github.com/Zackriya-Solutions/ffmpeg-binaries/releases/download/0.0.1/ffmpeg80arm.zip
    sum=0d4efcaf6a098430a708e0af694a84792938921fa126162787ae98c6151d7a95
    curl -fsSL -o "$work/ffmpeg.zip" "$url"
    echo "$sum  $work/ffmpeg.zip" | shasum -a 256 -c - >/dev/null || { echo "The FFmpeg download was damaged." >&2; exit 1; }
    mkdir "$work/ffmpeg" && unzip -q "$work/ffmpeg.zip" ffmpeg -d "$work/ffmpeg"
    ffmpeg="$work/ffmpeg/ffmpeg"
fi
if otool -L "$ffmpeg" | tail -n +2 | grep -Ev '^\s+(/usr/lib/|/System/)' >&2; then
    echo "This FFmpeg needs the libraries above, which other Macs don't have." >&2
    exit 1
fi

speakers="${SPEAKERS:-}"
if [ -z "$speakers" ]; then
    speakers="$work/meetily-diarization"
    "$here/../speakers/build.sh" "$speakers"
fi

app="$work/Meetily Blood.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$program" "$app/Contents/MacOS/meetily"
# `encoder.blood` looks for it beside the program.
install -m 755 "$ffmpeg" "$app/Contents/MacOS/ffmpeg"
# `files/turns.blood` looks for it beside the program too.
install -m 755 "$speakers" "$app/Contents/MacOS/meetily-diarization"
cp "$icons/icon.icns" "$app/Contents/Resources/meetily.icns"
cat > "$app/Contents/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleDisplayName</key><string>Meetily Blood</string>
    <key>CFBundleExecutable</key><string>meetily</string>
    <key>CFBundleIconFile</key><string>meetily</string>
    <key>CFBundleIdentifier</key><string>com.meetily.ai.blood</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>Meetily Blood</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
    <key>LSMinimumSystemVersion</key><string>15.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>NSMicrophoneUsageDescription</key><string>Meetily records the microphone during meetings that you record, to write down what is said.</string>
    <key>NSAudioCaptureUsageDescription</key><string>Meetily records the sound of other apps during meetings that you record, to write down what the other people say.</string>
</dict>
</plist>
END
codesign --force --sign - "$app/Contents/MacOS/ffmpeg"
codesign --force --sign - "$app/Contents/MacOS/meetily-diarization"
codesign --force --sign - --identifier com.meetily.ai.blood "$app"
codesign --verify --strict "$app"
rm -rf "$out/Meetily Blood.app"
ditto "$app" "$out/Meetily Blood.app"
echo "Built $out/Meetily Blood.app"

# A disk image to drag the app from into Applications.
mkdir "$work/disk"
ditto "$app" "$work/disk/Meetily Blood.app"
ln -s /Applications "$work/disk/Applications"
dmg="$out/meetily-blood-$version-macos-arm64.dmg"
rm -f "$dmg"
hdiutil create -quiet -volname "Meetily Blood" -srcfolder "$work/disk" -fs APFS -format UDZO "$dmg"
echo "Built $dmg"
