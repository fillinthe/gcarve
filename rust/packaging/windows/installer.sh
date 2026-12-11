#!/bin/sh
# The Windows setup program, from the three zips build.sh made (x64, win7-x64, win7-x86):
#   sh installer.sh  ->  rust/packaging/out/GCarve-<version>-Windows-setup.exe   (needs NSIS: brew install makensis)
# What it does on the PC: see installer.nsi. Not code-signed (SmartScreen asks once, as for the zip's program).
. "$(dirname "$0")/../env.sh"
command -v makensis >/dev/null || { echo "needs NSIS: brew install makensis"; exit 1; }
SRC="$OUT/setup-src"; rm -rf "$SRC"; mkdir -p "$SRC"
for V in x64 win7-x64 win7-x86; do
  Z="$OUT/GCarve-$VERSION-Windows-$V.zip"
  [ -f "$Z" ] || { echo "missing $Z (sh build.sh $V)"; exit 1; }
  unzip -q "$Z" -d "$SRC"
done
SETUP="$OUT/GCarve-$VERSION-Windows-setup.exe"
makensis -V2 -DVERSION="$VERSION" -DSRC="$SRC" -DICON="$REPO/app/branding/appicon.ico" -DOUTFILE="$SETUP" "$PKG/windows/installer.nsi"
rm -rf "$SRC"
ls -l "$SETUP"
