#!/usr/bin/env bash
# MariaDB's own `mariadb` client, run inside the dev container (for the CLI
# value test). Homebrew's mysql 9 client can't log in to MariaDB: it dropped the
# mysql_native_password plugin. Host and port arguments name the published
# port, so they're replaced with the container's own; the password comes
# from MYSQL_PWD.
set -euo pipefail
args=()
while (($#)); do
  case "$1" in
    -h | -P) shift 2 ;;
    *) args+=("$1"); shift ;;
  esac
done
exec docker exec -i -e MYSQL_PWD rust-table-dev-mariadb114-1 mariadb -h 127.0.0.1 -P 3306 "${args[@]}"
