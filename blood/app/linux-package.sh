#!/bin/bash
# Packs the app that `app/linux.sh CHECKOUT build PROGRAM` made: app/linux-package.sh PROGRAM FOLDER
#
# Makes a .deb, which needs Debian or Ubuntu to build. With linuxdeploy on the path it also makes an
# AppImage, which gets the `ffmpeg` that is on the path. Meetings, recordings and models stay when the
# app is removed.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
icons="$here/../../frontend/src-tauri/icons"
version="$(sed -n 's/^pub const VERSION: str = "\(.*\)"$/\1/p' "$here/app.blood")"
program="$(realpath "$1")"
mkdir -p "$2"
out="$(cd "$2" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The graphics library is Blood's own, so it goes beside the program, which then looks for it there.
# The place is written over the one that Blood puts in, which is longer.
root="$work/deb"
lib="$root/usr/lib/meetily-blood"
install -D "$program" "$lib/meetily"
install -m 644 "$(ldd "$program" | awk '/libwgpu_native/ { print $3 }')" "$lib/libwgpu_native.so"
perl -0777 -pi -e 's{\0/usr/local/lib\0}{"\0\$ORIGIN" . "\0" x 8}e' "$lib/meetily"
readelf -d "$lib/meetily" | grep -q 'RUNPATH.*\[$ORIGIN\]' || { echo "Couldn't change where the program looks for its library." >&2; exit 1; }

# The desktop finds the window's icon by these names: Blood names a window after its title on Wayland,
# and after the program on X11.
mkdir -p "$root/usr/bin" "$root/usr/share/applications"
ln -s ../lib/meetily-blood/meetily "$root/usr/bin/meetily-blood"
cat > "$root/usr/share/applications/meetily.desktop" <<END
[Desktop Entry]
Type=Application
Name=Meetily Blood
Comment=Records meetings, writes down who says what, and summarizes it, on your computer
Exec=meetily-blood
Icon=meetily-blood
StartupWMClass=meetily
Categories=AudioVideo;Audio;Office;
END
for size in 32 128 256 512; do
    install -Dm 644 "$icons/icon_${size}x$size.png" "$root/usr/share/icons/hicolor/${size}x$size/apps/meetily-blood.png"
done
install -Dm 644 "$here/../../LICENSE.md" "$root/usr/share/doc/meetily-blood/copyright"

mkdir "$work/debian" "$root/DEBIAN"
echo "Source: meetily-blood" > "$work/debian/control"
needs="$(cd "$work" && dpkg-shlibdeps --ignore-missing-info -l"$lib" -O "$lib/meetily" "$lib/libwgpu_native.so" 2>/dev/null | sed 's/^shlibs:Depends=//')"
cat > "$root/DEBIAN/control" <<END
Package: meetily-blood
Version: $version
Architecture: amd64
Maintainer: Meetily
Section: sound
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $needs, ffmpeg, curl, tar, libstdc++6, libvulkan1, mesa-vulkan-drivers | vulkan-icd
Recommends: zenity | kdialog
Description: Meeting recorder that transcribes and summarizes on your computer
 Records the microphone and the system audio, writes down who says what, and
 writes a summary, with models that it downloads.
END
dpkg-deb --root-owner-group --build "$root" "$out/meetily-blood_${version}_amd64.deb"

if command -v linuxdeploy > /dev/null; then
    dir="$work/AppDir"
    mkdir "$dir"
    cp -r "$root/usr" "$dir/usr"
    # linuxdeploy wants the program itself in `bin`, and FFmpeg is looked for beside it.
    rm "$dir/usr/bin/meetily-blood"
    mv "$dir/usr/lib/meetily-blood/meetily" "$dir/usr/bin/meetily"
    sed -i 's/^Exec=.*/Exec=meetily/' "$dir/usr/share/applications/meetily.desktop"
    LD_LIBRARY_PATH="$dir/usr/lib/meetily-blood${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" OUTPUT="$out/meetily-blood_${version}_amd64.AppImage" \
        linuxdeploy --appdir "$dir" -e "$dir/usr/bin/meetily" -e "$(command -v ffmpeg)" -d "$dir/usr/share/applications/meetily.desktop" --output appimage
fi
