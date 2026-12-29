#!/bin/bash
set -eu
tmp=$(mktemp -d)
server=
cleanup() {
    if [ -n "$server" ]; then
        kill -TERM "$server" 2>/dev/null || true
        wait "$server" || true
    fi
    rm -f "$tmp"/{key.pem,cert.pem,zap.toml,server.log,first.pem,second.pem}
    rmdir "$tmp"
}
trap cleanup EXIT
issue_cert() {
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
        -addext 'subjectAltName=DNS:localhost' -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>/dev/null
}
issue_cert
cp "$tmp/cert.pem" "$tmp/first.pem"
printf '%s\n' 'listen = "127.0.0.1:18443"' \
    "document_root = \"$PWD/www\"" '[php_pool]' "executable = \"$(command -v php-cgi)\"" \
    'workers = 2' 'max_requests = 8' '[tls]' 'certificate = "cert.pem"' 'private_key = "key.pem"' > "$tmp/zap.toml"
target/release/zap-server check --config "$tmp/zap.toml"
target/release/zap-server serve --config "$tmp/zap.toml" > "$tmp/server.log" 2>&1 &
server=$!
fetch() {
    curl --max-time 5 --silent --fail --cacert "$tmp/$1.pem" --resolve localhost:18443:127.0.0.1 \
        https://localhost:18443/probe.php
}
for i in {1..50}; do
    if fetch first | grep -q 'ZAP reached PHP'; then break; fi
    sleep 0.1
done
fetch first | grep -q 'ZAP reached PHP'
load() {
    for i in {1..25}; do fetch first | grep -q 'ZAP reached PHP'; done
}
load & first=$!
load & second=$!
wait "$first"
wait "$second"
issue_cert
cp "$tmp/cert.pem" "$tmp/second.pem"
kill -HUP "$server"
for i in {1..50}; do
    if fetch second | grep -q 'ZAP reached PHP'; then break; fi
    sleep 0.1
done
fetch second | grep -q 'ZAP reached PHP'
kill -TERM "$server"
wait "$server"
server=
grep -q 'TLS certificate reloaded' "$tmp/server.log"
grep -q 'Recycling PHP worker' "$tmp/server.log"
