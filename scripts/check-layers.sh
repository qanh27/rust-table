#!/usr/bin/env bash
# Enforces the crate stack rt-core <- rt-sql <- rt-nosql <- rt-driver <- rt-service <- rt-app
# and which crates may import GPUI, drivers and tokio.
# Reads [dependencies] only; dev-dependencies (tests) may reach further down.
set -euo pipefail
cd "$(dirname "$0")/.."

allowed_internal() {
  case "$1" in
    rt-core) echo "" ;;
    rt-sql) echo "rt-core" ;;
    rt-nosql) echo "rt-core rt-sql" ;;
    rt-driver) echo "rt-core rt-sql rt-nosql" ;;
    rt-service) echo "rt-core rt-sql rt-nosql rt-driver" ;;
    rt-app) echo "rt-core rt-sql rt-service" ;;
    rt-testutil) echo "rt-core rt-sql rt-nosql rt-driver rt-service" ;;
    *) echo "__unknown__" ;;
  esac
}

# External crates and the only crates allowed to depend on them.
rule_for() {
  case "$1" in
    gpui-kit|gpui|gpui-component) echo "rt-app" ;;
    tokio-postgres|postgres-native-tls|tokio-postgres-rustls|mysql_async|russh|russh-keys|rustls|tokio-rustls|rustls-platform-verifier) echo "rt-driver rt-testutil" ;;
    # rt-app: its own history.sqlite, app storage, never a user database.
    rusqlite) echo "rt-driver rt-testutil rt-app" ;;
    duckdb|mongodb) echo "rt-driver rt-testutil" ;;
    tokio) echo "rt-driver rt-service rt-testutil" ;;
    *) echo "*" ;;
  esac
}

fail=0
for manifest in crates/*/Cargo.toml; do
  crate=$(basename "$(dirname "$manifest")")
  allowed=$(allowed_internal "$crate")
  if [ "$allowed" = "__unknown__" ]; then
    echo "check-layers: $crate is not in the stack; add it to scripts/check-layers.sh"; fail=1; continue
  fi
  # Dependency names in [dependencies] (and target-specific dependencies), not dev/build.
  deps=$(awk '
    /^\[/ { in_deps = ($0 ~ /^\[(target\..*\.)?dependencies\]$/) ; next }
    in_deps && /^[A-Za-z0-9_-]+[[:space:]]*[=.]/ { sub(/[[:space:]]*[=.].*/, ""); print }
  ' "$manifest")
  for dep in $deps; do
    if [[ "$dep" == rt-* ]]; then
      if [[ " $allowed " != *" $dep "* ]]; then
        echo "check-layers: $crate must not depend on $dep (allowed: ${allowed:-none})"; fail=1
      fi
    else
      who=$(rule_for "$dep")
      if [ "$who" != "*" ] && [[ " $who " != *" $crate "* ]]; then
        echo "check-layers: only $who may depend on $dep, found in $crate"; fail=1
      fi
    fi
  done
done
[ $fail -eq 0 ] && echo "check-layers: ok"
exit $fail
