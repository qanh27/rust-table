# Source this after `docker compose -f dev/compose.yml up -d`.
# Each URL points at a server the test helpers create fresh databases on.
export RT_TEST_PG14="postgres://rt:rt@127.0.0.1:54314/postgres"
export RT_TEST_PG17="postgres://rt:rt@127.0.0.1:54317/postgres"
export RT_TEST_MYSQL80="mysql://root:rt@127.0.0.1:33080"
export RT_TEST_MYSQL84="mysql://root:rt@127.0.0.1:33084"
export RT_TEST_MARIADB114="mysql://root:rt@127.0.0.1:33114"
export RT_TEST_SSH="ssh://rt:rt@127.0.0.1:2222"
# M1-07 compares values with each engine's CLI; MariaDB's runs in its container.
export RT_TEST_MARIADB_CLI="$PWD/dev/mariadb-cli.sh"
# M1-08 TLS servers, started by dev/tls-up.sh (tests skip when unset).
export RT_TEST_TLS_DIR="$PWD/dev/tls"
export RT_TEST_PGTLS="postgres://rt:rt@localhost:54399/postgres"
export RT_TEST_PGTLS_EXPIRED="postgres://rt:rt@localhost:54398/postgres"
export RT_TEST_MYTLS="mysql://root:rt@localhost:33099"
export RT_TEST_MYTLS_EXPIRED="mysql://root:rt@localhost:33098"
# M1-09 SSH tunnel tests: keys from dev/ssh-up.sh; the database as the SSH server sees it.
export RT_TEST_SSH_KEYS="$PWD/dev/ssh"
export RT_TEST_SSH_DB="postgres://rt:rt@pg17:5432/postgres"
# M1-14: the real-Keychain test (writes a rust-table-test item briefly).
export RT_TEST_KEYCHAIN=1
