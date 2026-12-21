#!/usr/bin/env bash
# For the release workflow: imports $CERT_P12 (Base64, password $CERT_PASSWORD) into a temporary
# keychain and sets TMEE_SIGN_IDENTITY for the following steps. Changes the keychain search list,
# so don't run it on your own Mac.
set -euo pipefail

if [ -z "${CERT_P12:-}" ]; then
  echo "::warning::No signing certificate: this release is ad-hoc signed, so macOS asks for all permissions again after the update."
  exit 0
fi

keychain="$RUNNER_TEMP/signing.keychain-db"
password="$(uuidgen)"
p12="$RUNNER_TEMP/cert.p12"
trap 'rm -f "$p12"' EXIT
base64 --decode <<<"$CERT_P12" >"$p12"

security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 7200 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$p12" -k "$keychain" -P "$CERT_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" login.keychain-db

# By hash: a self-signed certificate isn't trusted, so it is no "valid" identity, but it can sign.
identity="$(security find-identity -p codesigning "$keychain" | awk '/^ *1\)/ { print $2; exit }')"
[ -n "$identity" ] || { echo "no code signing identity in the certificate" >&2; exit 1; }
echo "TMEE_SIGN_IDENTITY=$identity" >>"$GITHUB_ENV"
