#!/usr/bin/env bash
# TLS test servers (M1-08), using the certificates in dev/tls (made by
#   cargo run -p rt-testutil --bin gen-tls -- dev/tls):
#   rt-pgtls     Postgres 17 on 54399, server.crt (valid for "localhost" only),
#                plain connections allowed; "certuser" must show client.crt.
#   rt-pgtls-old Postgres 17 on 54398, expired.crt.
#   rt-mytls     MySQL 8.4 on 33099, server.crt, TLS required (require_secure_transport).
#   rt-mytls-old MySQL 8.4 on 33098, expired.crt.
# Then: source dev/test-env.sh (sets RT_TEST_*TLS*). Stop with:
#   docker rm -f rt-pgtls rt-pgtls-old rt-mytls rt-mytls-old
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f dev/tls/expired.key ] || cargo run -q -p rt-testutil --bin gen-tls -- dev/tls
chmod 644 dev/tls/*
cat > dev/tls/pg_hba.conf <<'EOF'
local   all       all                trust
hostssl all       certuser  all      scram-sha-256 clientcert=verify-full
host    all       certuser  all      reject
host    all       all       all      scram-sha-256
EOF
docker rm -f rt-pgtls rt-pgtls-old rt-mytls rt-mytls-old >/dev/null 2>&1 || true

# Postgres refuses a key it does not own: copy it and chown it before starting.
pg() { # name port cert
  docker run -d --name "$1" -e POSTGRES_USER=rt -e POSTGRES_PASSWORD=rt -p "$2:5432" \
    -v "$PWD/dev/tls:/certs:ro" --entrypoint bash postgres:17 -c \
    "cp /certs/$3.crt /certs/$3.key /certs/pg_hba.conf /tmp/ && chown postgres /tmp/$3.key /tmp/pg_hba.conf && chmod 600 /tmp/$3.key && exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/tmp/$3.crt -c ssl_key_file=/tmp/$3.key -c ssl_ca_file=/certs/ca.crt -c hba_file=/tmp/pg_hba.conf" >/dev/null
}
my() { # name port cert
  docker run -d --name "$1" -e MYSQL_ROOT_PASSWORD=rt -p "$2:3306" -v "$PWD/dev/tls:/certs:ro" mysql:8.4 \
    --ssl-ca=/certs/ca.crt --ssl-cert="/certs/$3.crt" --ssl-key="/certs/$3.key" --require-secure-transport=ON >/dev/null
}
pg rt-pgtls 54399 server
pg rt-pgtls-old 54398 expired
my rt-mytls 33099 server
my rt-mytls-old 33098 expired
# Ready when each answers (MySQL takes ~20 s on first start).
for i in $(seq 1 90); do
  ok=0
  for c in rt-pgtls rt-pgtls-old; do docker exec "$c" pg_isready -q -h 127.0.0.1 -U rt && ok=$((ok + 1)); done
  for c in rt-mytls rt-mytls-old; do docker exec "$c" mysqladmin ping -h 127.0.0.1 -prt --silent >/dev/null 2>&1 && ok=$((ok + 1)); done
  [ "$ok" = 4 ] && break
  sleep 1
done
[ "$ok" = 4 ] || { echo "TLS servers did not start" >&2; exit 1; }
echo "started rt-pgtls (54399), rt-pgtls-old (54398), rt-mytls (33099), rt-mytls-old (33098)"
