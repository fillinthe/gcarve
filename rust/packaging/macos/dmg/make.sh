#!/bin/sh
# make.sh <GCarve.app> <out.dmg>: the drag-to-Applications dmg, made by the GWorkshop install-window kit that every
# app shares (gworkshop/apps-standard/dmg: dmgbuild settings, no Finder, no checked-in .DS_Store).
# background.tiff here is a copy of the kit's backgrounds/gcarve.tiff: copy it again when the kit's changes.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
KIT="${GWORKSHOP_DMG_KIT:-$HERE/../../../../../gworkshop/apps-standard/dmg}"
[ -f "$KIT/make-dmg.sh" ] || { echo "install-window kit not found at $KIT (set GWORKSHOP_DMG_KIT)" >&2; exit 1; }
sh "$KIT/make-dmg.sh" "$1" "$HERE/background.tiff" "$2"
