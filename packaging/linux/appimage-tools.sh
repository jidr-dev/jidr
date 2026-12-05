#!/usr/bin/env bash
# Downloads the pinned appimagetool and AppImage runtime that
# `cargo xtask release` packs the AppImage with (#50, D52), checks their
# SHA-256 (the digests GitHub publishes for the release assets), and prints
# the environment for xtask: APPIMAGETOOL and APPIMAGE_RUNTIME.
#
# usage: packaging/linux/appimage-tools.sh <dir> >> "$GITHUB_ENV"
set -euo pipefail

dir="${1:?usage: appimage-tools.sh <dir>}"
mkdir -p "$dir"

tool="$dir/appimagetool-x86_64.AppImage"
tool_url="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"
tool_sha="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"

runtime="$dir/runtime-x86_64"
runtime_url="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
runtime_sha="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"

fetch() { # url file sha
  curl -fsSL --retry 3 -o "$2" "$1"
  echo "$3  $2" | sha256sum --check --quiet - >&2
}
fetch "$tool_url" "$tool" "$tool_sha"
fetch "$runtime_url" "$runtime" "$runtime_sha"
chmod +x "$tool"
echo "APPIMAGETOOL=$tool"
echo "APPIMAGE_RUNTIME=$runtime"
