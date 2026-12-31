#!/usr/bin/env bash
# Makes fullchain.pem and privkey.pem in a folder: signed by itself, valid for 13
# days, for the names that the tests use and the address that is given.
set -euo pipefail
mkdir -p "$1"
cd "$1"
cat > request.cnf <<END
[req]
distinguished_name = name
x509_extensions = extensions
prompt = no
[name]
CN = play.example.com
[extensions]
basicConstraints = critical, CA:FALSE
subjectAltName = DNS:play.example.com, DNS:localhost, IP:127.0.0.1${2:+, IP:$2}
END
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -sha256 \
  -days 13 -config request.cnf -keyout privkey.pem -out fullchain.pem
