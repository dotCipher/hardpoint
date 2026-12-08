#!/bin/sh
# Create a local, self-signed macOS code-signing identity ("Hardpoint Local")
# in your login keychain so macOS TCC permissions (Input Monitoring, Files and
# Folders) stay intact across future `hardpoint update --program` rebuilds.
#
# Nothing here uses sudo, nothing leaves your machine, and the private key is
# stored directly in your macOS login keychain with codesign access.
set -eu

NAME="${1:-Hardpoint Local}"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if [ "$(uname -s)" != "Darwin" ]; then
    echo "This helper is for macOS only." >&2
    exit 1
fi

if security find-identity -p codesigning "$KEYCHAIN" 2>/dev/null | grep -Fq "\"$NAME\""; then
    echo "Code-signing identity already exists in login keychain: $NAME"
    exit 0
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/hardpoint-sign.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/cert.cnf" <<EOF
[ req ]
default_bits       = 2048
distinguished_name = dn
x509_extensions    = codesign_ext
prompt             = no

[ dn ]
CN = $NAME

[ codesign_ext ]
basicConstraints       = critical, CA:false
keyUsage               = critical, digitalSignature
extendedKeyUsage       = critical, codeSigning
subjectKeyIdentifier   = hash
EOF

openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$tmp/key.pem" \
    -out "$tmp/cert.pem" \
    -days 3650 \
    -config "$tmp/cert.cnf" >/dev/null 2>&1

pass=$(openssl rand -hex 16)
openssl pkcs12 -export \
    -inkey "$tmp/key.pem" \
    -in "$tmp/cert.pem" \
    -out "$tmp/id.p12" \
    -passout "pass:$pass" \
    -legacy >/dev/null 2>&1 || \
openssl pkcs12 -export \
    -inkey "$tmp/key.pem" \
    -in "$tmp/cert.pem" \
    -out "$tmp/id.p12" \
    -passout "pass:$pass" >/dev/null 2>&1

security import "$tmp/id.p12" \
    -k "$KEYCHAIN" \
    -P "$pass" \
    -T /usr/bin/codesign \
    -T /usr/bin/security >/dev/null

echo "Created local code-signing identity in login keychain: $NAME"
echo "Hardpoint rebuilds will now use it automatically to preserve macOS permissions."
echo "Note: if macOS prompts to trust it for Code Signing, or to make it show as trusted"
echo "in Keychain Access, open Keychain Access -> login -> \"$NAME\" -> Trust -> Code Signing -> Always Trust."
