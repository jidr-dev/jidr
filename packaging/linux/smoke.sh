#!/usr/bin/env bash
# Checks the Linux packages that `cargo xtask release` wrote to <dist> (#50,
# D55): the checksums match, each package has the layout the docs describe
# (jidr and jidr-gui, the x86_64 on-device helper and the fingerprint injector
# next to them, the .desktop
# file and icons, the licences), and jidr runs and reports the release's
# version. The AppImage is checked when it was built (APPIMAGETOOL set).
#
# usage: packaging/linux/smoke.sh <dist>
set -euo pipefail

# Absolute, because the AppImage is run from inside $tmp.
dist="$(cd "${1:?usage: smoke.sh <dist>}" && pwd)"
version="$(cat "$dist/VERSION")"
name="jidr-${version}-x86_64-unknown-linux-gnu"
tarball="$dist/$name.tar.gz"
deb="$dist/jidr_${version}_amd64.deb"
appimage="$dist/Jidr-${version}-x86_64.AppImage"
id="ly.jidr.Jidr"

(cd "$dist" && sha256sum --check SHA256SUMS.txt)
for f in "$tarball" "$deb"; do
  [ -f "$f" ] || { echo "smoke: $(basename "$f") is missing" >&2; exit 1; }
  (cd "$dist" && sha256sum --check "$(basename "$f").sha256")
done

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

need() { # dir file...
  local dir="$1"; shift
  for f in "$@"; do
    [ -e "$dir/$f" ] || { echo "smoke: $f is missing from $(basename "$dir")" >&2; exit 1; }
  done
}

# Tarball.
tar -xzf "$tarball" -C "$tmp"
need "$tmp/$name" jidr jidr-gui helper/x86_64/jidr-helper helper/jidr-fingerprint.dex LICENSE-APACHE LICENSE-GPL NOTICE \
  "share/applications/$id.desktop" "share/icons/hicolor/256x256/apps/$id.png"
[ -x "$tmp/$name/jidr" ] && [ -x "$tmp/$name/jidr-gui" ] || { echo "smoke: the binaries are not executable" >&2; exit 1; }

# Through a symlink, as the install docs put it on PATH.
mkdir -p "$tmp/bin"
ln -s "$tmp/$name/jidr" "$tmp/bin/jidr"
reported="$("$tmp/bin/jidr" --version)"
[ "$reported" = "jidr $version" ] || { echo "smoke: jidr --version says '$reported', expected 'jidr $version'" >&2; exit 1; }

# .deb.
dpkg-deb --info "$deb" | grep -q "Version: $version" || { echo "smoke: the .deb isn't version $version" >&2; exit 1; }
dpkg-deb -x "$deb" "$tmp/deb"
need "$tmp/deb" usr/bin/jidr usr/bin/jidr-gui usr/lib/jidr/jidr usr/lib/jidr/jidr-gui \
  usr/lib/jidr/helper/x86_64/jidr-helper usr/lib/jidr/helper/jidr-fingerprint.dex "usr/share/applications/$id.desktop" \
  "usr/share/icons/hicolor/256x256/apps/$id.png" usr/share/doc/jidr/copyright
[ "$(readlink "$tmp/deb/usr/bin/jidr")" = "../lib/jidr/jidr" ] || { echo "smoke: /usr/bin/jidr doesn't link to /usr/lib/jidr/jidr" >&2; exit 1; }
[ "$("$tmp/deb/usr/bin/jidr" --version)" = "jidr $version" ] || { echo "smoke: the .deb's jidr is not $version" >&2; exit 1; }

# AppImage.
if [ -f "$appimage" ]; then
  (cd "$dist" && sha256sum --check "$(basename "$appimage").sha256")
  [ -x "$appimage" ] || chmod +x "$appimage"
  (cd "$tmp" && "$appimage" --appimage-extract > /dev/null)
  need "$tmp/squashfs-root" AppRun "$id.desktop" "$id.png" usr/lib/jidr/jidr usr/lib/jidr/jidr-gui \
    usr/lib/jidr/helper/x86_64/jidr-helper usr/lib/jidr/helper/jidr-fingerprint.dex
  grep -q "version=\"$version\"" "$tmp/squashfs-root/AppRun" || { echo "smoke: AppRun isn't for $version" >&2; exit 1; }
  echo "smoke: $(basename "$appimage") ok"
else
  echo "smoke: no AppImage (APPIMAGETOOL wasn't set)"
fi
echo "smoke: $name.tar.gz and $(basename "$deb") ok ($reported)"
