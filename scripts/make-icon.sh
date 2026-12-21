#!/usr/bin/env bash
# Renders macos/bundle/AppIcon.icns from AppIcon.svg and, for 16 and 32 pixels, AppIcon-small.svg.
set -euo pipefail

cd "$(dirname "$0")/../macos/bundle"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
set="$work/AppIcon.iconset"
mkdir "$set"

render() { # <pixels> <file name>
  local source=AppIcon.svg
  if [ "$1" -le 32 ]; then source=AppIcon-small.svg; fi
  sips -s format png -z "$1" "$1" "$source" --out "$set/$2.png" >/dev/null
}
for size in 16 32 128 256 512; do
  render "$size" "icon_${size}x${size}"
  render "$((size * 2))" "icon_${size}x${size}@2x"
done
iconutil --convert icns --output AppIcon.icns "$set"
echo "Wrote $PWD/AppIcon.icns"
