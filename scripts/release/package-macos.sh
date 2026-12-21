#!/usr/bin/env bash
# Builds a release Tmee.app and packages target/dist/Tmee-<version>-macos-arm64.dmg (+ .sha256).
#
# Signs with $TMEE_SIGN_IDENTITY, default "-" (ad-hoc). Needs cargo-about.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

command -v cargo-about >/dev/null || {
  echo "cargo-about is missing: cargo install cargo-about --locked --features cli" >&2
  exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Licenses of everything in the binary. Fails on a license that about.toml doesn't accept.
mkdir "$work/resources" "$work/image"
licenses="$work/resources/THIRD-PARTY-LICENSES.txt"
cargo about generate --locked --fail -m crates/tmee-app/Cargo.toml about.hbs -o "$licenses"

# cargo-about lists the crate with the Lucide icons, but not the license of the icons.
metadata="$(cargo metadata --locked --format-version 1)"
icons="$(sed -n 's/.*"manifest_path":"\([^"]*gpui-kit-assets-[^"]*\)\/Cargo\.toml".*/\1/p' <<<"$metadata")"
{
  printf '\n%080d\nLucide icons\n\n' 0 | tr 0 =
  cat "$icons/LICENSE-LUCIDE"
} >>"$licenses"

TMEE_EXTRA_RESOURCES="$work/resources" scripts/bundle-macos.sh --release

target_dir="$(sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' <<<"$metadata")"
app="$target_dir/release/Tmee.app"
version="$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")"
name="Tmee-$version-macos-arm64.dmg"
dist="$target_dir/dist"
[ "$(lipo -archs "$app/Contents/MacOS/Tmee")" = arm64 ]

mkdir -p "$dist"
rm -f "$dist/$name" "$dist/$name.sha256"
ditto "$app" "$work/image/Tmee.app"
ln -s /Applications "$work/image/Applications"
# hdiutil sometimes fails with "Resource busy" on CI runners.
for _ in 1 2 3; do
  hdiutil create -volname Tmee -srcfolder "$work/image" -fs HFS+ -format UDZO -ov "$dist/$name" && break
  sleep 3
done
hdiutil verify -quiet "$dist/$name"

(cd "$dist" && shasum -a 256 "$name" >"$name.sha256")
echo "Built $dist/$name"
