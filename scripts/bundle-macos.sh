#!/usr/bin/env bash
# Builds tmee-app and assembles a signed Tmee.app in target/<profile>/.
#
#   scripts/bundle-macos.sh [--release]
#
# Files in the folder $TMEE_EXTRA_RESOURCES, if set, are added to the app's resources.
# Signs with $TMEE_SIGN_IDENTITY, default "-" (ad-hoc). No entitlements are needed: the app is
# not sandboxed and does not use the hardened runtime.
set -euo pipefail

profile=debug
cargo_args=()
case "${1:-}" in
  --release) profile=release; cargo_args+=(--release) ;;
  "") ;;
  *) echo "usage: $0 [--release]" >&2; exit 2 ;;
esac

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# runtime_shaders: Metal shaders are compiled at runtime, so no Xcode `metal` compiler is needed.
cargo build -p tmee-app --features gpui_platform/runtime_shaders ${cargo_args[@]+"${cargo_args[@]}"}

target_dir="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
out="$target_dir/$profile"
app="$out/Tmee.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp macos/bundle/Info.plist "$app/Contents/Info.plist"
cp "$out/tmee-app" "$app/Contents/MacOS/Tmee"
cp LICENSE "$app/Contents/Resources/LICENSE"
cp macos/bundle/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
# The languages Tmee speaks, as macOS finds them: it asks for permissions in the user's one and
# offers them under Language & Region.
cp -R macos/bundle/*.lproj "$app/Contents/Resources/"

# The build number is the commit count, so it always increases.
version="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml)"
[ -n "$version" ] || { echo "no workspace version in Cargo.toml" >&2; exit 1; }
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$(git rev-list --count HEAD)" "$app/Contents/Info.plist"

# Extra files for the bundle; they have to be there before signing.
if [ -n "${TMEE_EXTRA_RESOURCES:-}" ]; then
  cp -R "$TMEE_EXTRA_RESOURCES"/. "$app/Contents/Resources/"
fi

identity="${TMEE_SIGN_IDENTITY:--}"
codesign --force --sign "$identity" --timestamp=none "$app"
codesign --verify --strict "$app"

echo "Built $app (signed with identity: $identity)"
if [ "$identity" = "-" ]; then
  cat <<'NOTE'

Note: ad-hoc signatures change on every rebuild, so macOS treats each build as a new app and
asks for Microphone / System Audio / Screen Recording permission again. For a stable identity,
create a self-signed code signing certificate once:
  Keychain Access → Certificate Assistant → Create a Certificate…
  Name: "Tmee Dev", Identity Type: Self Signed Root, Certificate Type: Code Signing
then build with:
  TMEE_SIGN_IDENTITY="Tmee Dev" scripts/bundle-macos.sh
NOTE
fi
