#!/bin/sh
# Throwaway certificates for the TLS fixtures. Nothing here is trusted by anything outside the fixture run.
#   certs.sh <private-dir> <public-dir>
# <private-dir> (mode 700, never mounted into the sandbox) gets every private key; <public-dir> gets only the
# certificates the PPM servers may read as "SSL tab" files.
#
# Authorities
#   ca.pem         the CA that signs the server certificates below
#   ca2.pem        an unrelated CA (a client that trusts only this one must refuse every server)
# Server certificates (<name>.crt / <name>.key in <private-dir>)
#   good           signed by ca, names 127.0.0.1 and localhost
#   dnsonly        signed by ca, names localhost only (an address connection finds no match)
#   wronghost      signed by ca, names db.other.test and 10.9.8.7
#   expired        signed by ca and naming 127.0.0.1 / localhost; tls-control.py re-signs it for a few seconds when the scenario is
#                  asked for and waits until it has expired (MySQL refuses to load a certificate that is already expired)
#   clientauth     signed by ca, valid names, but an extended key usage of clientAuth only
#   selfsigned     its own signer, CA:TRUE (what `openssl req -x509` makes), names 127.0.0.1 / localhost
#   selfsigned-leaf its own signer, CA:FALSE, same names
#   selfsigned-wronghost    its own signer, CA:TRUE, names db.other.test / 10.9.8.7 (trusted by equality, host name refused)
#   selfsigned-expired      its own signer, CA:TRUE, valid names; tls-control.py re-signs it for a few seconds and waits
#   selfsigned-clientauth   its own signer, CA:TRUE, valid names, but an extended key usage of clientAuth only
set -eu
priv=${1:?private dir}; pub=${2:?public dir}
umask 077
mkdir -p "$priv" "$pub"
chmod 700 "$priv"
cd "$priv"
quiet() { "$@" >/dev/null 2>&1; }
newkey() { quiet openssl genrsa -out "$1" 2048; }

newkey ca.key
quiet openssl req -x509 -new -key ca.key -sha256 -days 3 -subj "/CN=ppm-rs tls fixture CA" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
newkey ca2.key
quiet openssl req -x509 -new -key ca2.key -sha256 -days 3 -subj "/CN=ppm-rs tls fixture other CA" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca2.pem

leaf() { # name san [not_before not_after]
    name=$1; san=$2
    newkey "$name.key"
    quiet openssl req -new -key "$name.key" -subj "/CN=ppm-fixture-db" -out "$name.csr"
    printf 'subjectAltName=%s\nbasicConstraints=CA:FALSE\nextendedKeyUsage=%s\nkeyUsage=digitalSignature,keyEncipherment\n' "$san" "${EKU:-serverAuth}" > "$name.ext"
    if [ $# -ge 4 ]; then
        quiet openssl x509 -req -in "$name.csr" -CA ca.pem -CAkey ca.key -CAcreateserial -sha256 -not_before "$3" -not_after "$4" -extfile "$name.ext" -out "$name.crt"
    else
        quiet openssl x509 -req -in "$name.csr" -CA ca.pem -CAkey ca.key -CAcreateserial -sha256 -days 2 -extfile "$name.ext" -out "$name.crt"
    fi
}
leaf good "IP:127.0.0.1,DNS:localhost"
leaf dnsonly "DNS:localhost"
leaf wronghost "DNS:db.other.test,IP:10.9.8.7"
leaf expired "IP:127.0.0.1,DNS:localhost"
EKU=clientAuth leaf clientauth "IP:127.0.0.1,DNS:localhost"

selfsigned() { # name CA:TRUE|CA:FALSE
    newkey "$1.key"
    quiet openssl req -x509 -new -key "$1.key" -sha256 -days 2 -subj "/CN=ppm-fixture-db" \
        -addext "subjectAltName=IP:127.0.0.1,DNS:localhost" -addext "basicConstraints=$2" -out "$1.crt"
}
selfsigned selfsigned CA:TRUE
selfsigned selfsigned-leaf CA:FALSE
# Self-signed variants that need extensions of their own: CSR + extension file, signed by their own key.
selfvariant() { # name san eku
    newkey "$1.key"
    quiet openssl req -new -key "$1.key" -subj "/CN=ppm-fixture-db" -out "$1.csr"
    printf 'subjectAltName=%s\nbasicConstraints=CA:TRUE\nextendedKeyUsage=%s\n' "$2" "$3" > "$1.ext"
    quiet openssl x509 -req -in "$1.csr" -signkey "$1.key" -sha256 -days 2 -extfile "$1.ext" -out "$1.crt"
}
selfvariant selfsigned-wronghost "DNS:db.other.test,IP:10.9.8.7" serverAuth
selfvariant selfsigned-expired "IP:127.0.0.1,DNS:localhost" serverAuth
selfvariant selfsigned-clientauth "IP:127.0.0.1,DNS:localhost" clientAuth

# Public side: only certificates, readable by the servers under test.
for f in clientauth.crt ca.pem ca2.pem selfsigned.crt selfsigned-leaf.crt selfsigned-wronghost.crt selfsigned-expired.crt selfsigned-clientauth.crt; do cp "$f" "$pub/$f"; done
chmod 755 "$pub"; chmod 644 "$pub"/*
# The servers under test both read this disposable client identity, never the CA key.
quiet openssl pkcs8 -topk8 -in clientauth.key -out "$pub/client.enc" -v2 aes-256-cbc -passout pass:fixture-key
chmod 600 "$pub/client.enc"
# A file that is not PEM, for the "CA file is garbage" case.
printf 'this is not a certificate\n' > "$pub/not-pem.pem"; chmod 644 "$pub/not-pem.pem"
# The server certificates the containers are given must also be readable by the container users.
chmod 644 *.crt *.pem
chmod 644 *.key
