# Source this after `docker compose -f dev/compose.yml up -d`.
# Each URL points at a server the test helpers create fresh databases on.
export RT_TEST_PG14="postgres://rt:rt@127.0.0.1:54314/postgres"
export RT_TEST_PG17="postgres://rt:rt@127.0.0.1:54317/postgres"
export RT_TEST_MYSQL80="mysql://root:rt@127.0.0.1:33080"
export RT_TEST_MYSQL84="mysql://root:rt@127.0.0.1:33084"
export RT_TEST_MARIADB114="mysql://root:rt@127.0.0.1:33114"
export RT_TEST_SSH="ssh://rt:rt@127.0.0.1:2222"
# The value test compares values with each engine's CLI; MariaDB's runs in its container.
export RT_TEST_MARIADB_CLI="$PWD/dev/mariadb-cli.sh"
# TLS servers, started by dev/tls-up.sh (tests skip when unset).
export RT_TEST_TLS_DIR="$PWD/dev/tls"
export RT_TEST_PGTLS="postgres://rt:rt@localhost:54399/postgres"
export RT_TEST_PGTLS_EXPIRED="postgres://rt:rt@localhost:54398/postgres"
export RT_TEST_MYTLS="mysql://root:rt@localhost:33099"
export RT_TEST_MYTLS_EXPIRED="mysql://root:rt@localhost:33098"
# SSH tunnel tests: keys from dev/ssh-up.sh; the database as the SSH server sees it.
export RT_TEST_SSH_KEYS="$PWD/dev/ssh"
export RT_TEST_SSH_DB="postgres://rt:rt@pg17:5432/postgres"
# The real-Keychain test (writes a rust-table-test item briefly).
export RT_TEST_KEYCHAIN=1
# MongoDB (dev/compose.yml): one-node replica sets, and a standalone with a password.
export RT_TEST_MONGO7="mongodb://127.0.0.1:27070/?directConnection=true"
export RT_TEST_MONGO8="mongodb://127.0.0.1:27080/?directConnection=true"
export RT_TEST_MONGO8SOLO="mongodb://rt:rt@127.0.0.1:27081/?authSource=admin"
