#!/bin/sh
set -eu
# Certbot calls this only after successful renewal of a lineage.
test "$RENEWED_LINEAGE" = "/etc/letsencrypt/live/example.com" || exit 0
install -d -o root -g zap -m 0750 /etc/zap/tls
install -o root -g zap -m 0640 "$RENEWED_LINEAGE/fullchain.pem" /etc/zap/tls/fullchain.pem.new
install -o root -g zap -m 0640 "$RENEWED_LINEAGE/privkey.pem" /etc/zap/tls/privkey.pem.new
mv /etc/zap/tls/fullchain.pem.new /etc/zap/tls/fullchain.pem
mv /etc/zap/tls/privkey.pem.new /etc/zap/tls/privkey.pem
systemctl reload zap.service
