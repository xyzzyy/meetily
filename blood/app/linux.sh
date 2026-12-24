#!/bin/bash
# Builds or tests the app on Linux: app/linux.sh BLOOD_CHECKOUT build OUT | test | measure
#
# Blood 0.0.22 compiles C from outside packages with inline assembly off, and its own `ui` needs
# one such line on Linux. Packages in the workspace are exempt, so this copies ours into a Blood
# checkout (`git clone -b v0.0.22 https://github.com/anomalyco/blood`) and builds there. Use a
# checkout kept for this. Remove this script once `blood build meetily.app.main` links on Linux.
#
# It also patches the checkout: on Wayland, `ui` refuses files that are dropped on its windows.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
checkout="$(cd "$1" && pwd)"
[ -f "$checkout/pkg/ui/package.blood" ] || { echo "$checkout is not a Blood checkout" >&2; exit 1; }
export BLOOD_CC="${BLOOD_CC:-clang-20}"
for member in core store local summarize speech voices transcribe record files desktop app; do
    to="$checkout/apps/meetily-$member"
    rm -rf "${to:?}"
    cp -r "$here/$member" "$to"
    sed -i 's/, source: \.Blood//; s/, allow_callbacks: \[[^]]*\]//' "$to/package.blood"
done
rm -rf "$checkout/apps/meetily-core/bench/rust_baseline" "$checkout/apps/meetily-store/rust_baseline" "$checkout/apps/meetily-speech/rust_baseline"
cd "$checkout"
grep -q meetily pkg/ui/linux/wayland_linux.c || patch -p1 < "$here/app/wayland-drop.patch"
case "$2" in
    build) blood build meetily.app.main -o "$3" ;;
    test) blood test apps/meetily-app ;;
    measure) BLOOD_NO_VERDICT_CACHE=1 blood test apps/meetily-app -k "measure a database" --release --format=tty --show-output ;;
    *) echo "build OUT, test or measure" >&2; exit 1 ;;
esac
