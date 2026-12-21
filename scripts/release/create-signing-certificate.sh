#!/usr/bin/env bash
# Creates a self-signed code signing certificate for releases, valid for 20 years.
#
#   scripts/release/create-signing-certificate.sh <new-folder>
#
# Writes Tmee.p12 and password.txt there. Keep both somewhere safe and out of the repository: with a
# different certificate, macOS asks everybody for Tmee's permissions again.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <new-folder>" >&2; exit 2; }
umask 077
mkdir "$1"
cd "$1"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat >"$work/cert.cnf" <<'CNF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = Tmee Release
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
CNF

# macOS's own openssl: `security import` can't read the .p12 files of OpenSSL 3.
/usr/bin/openssl rand -hex 24 >password.txt
/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$work/cert.cnf" \
  -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -name "Tmee Release" -inkey "$work/key.pem" -in "$work/cert.pem" \
  -out Tmee.p12 -passout file:password.txt

cat <<NOTE
Created $PWD/Tmee.p12 and password.txt. To sign releases with it:

  base64 -i '$PWD/Tmee.p12' | gh secret set SIGNING_CERT_P12
  gh secret set SIGNING_CERT_PASSWORD < '$PWD/password.txt'
NOTE
