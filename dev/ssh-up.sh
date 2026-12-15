#!/usr/bin/env bash
# SSH test keys (M1-09) in dev/ssh, authorised for user rt in the SSH server
# container (default: the compose service; pass another container's name;
# run it for rust-table-dev-ssh2-1 too, the jump-host test's second server).
#   id_plain   no passphrase
#   id_enc     passphrase "spike pass"
#   id_agent   no passphrase; the tests load it into their own ssh-agent
set -euo pipefail
cd "$(dirname "$0")/.."
container="${1:-rust-table-dev-ssh-1}"
mkdir -p dev/ssh
[ -f dev/ssh/id_plain ] || ssh-keygen -q -t ed25519 -N "" -C rt-test-plain -f dev/ssh/id_plain
[ -f dev/ssh/id_enc ] || ssh-keygen -q -t ed25519 -N "spike pass" -C rt-test-enc -f dev/ssh/id_enc
[ -f dev/ssh/id_agent ] || ssh-keygen -q -t ed25519 -N "" -C rt-test-agent -f dev/ssh/id_agent
chmod 600 dev/ssh/id_plain dev/ssh/id_enc dev/ssh/id_agent
# The image creates /config/.ssh on first start; wait for it.
for i in $(seq 1 60); do docker exec "$container" test -d /config/.ssh && break; sleep 1; done
cat dev/ssh/id_plain.pub dev/ssh/id_enc.pub dev/ssh/id_agent.pub | docker exec -i "$container" sh -c \
  'cat > /config/.ssh/authorized_keys && chown rt:rt /config/.ssh/authorized_keys && chmod 600 /config/.ssh/authorized_keys'
# The tests fail logins on purpose; OpenSSH 9.8+ would then refuse this
# address for a while (PerSourcePenalties). Off for the test server only.
if ! docker exec "$container" grep -q '^PerSourcePenalties no' /config/sshd/sshd_config; then
  docker exec "$container" sh -c 'echo "PerSourcePenalties no" >> /config/sshd/sshd_config'
  docker restart "$container" >/dev/null
fi
# Ready when sshd listens.
for i in $(seq 1 60); do docker exec "$container" nc -z 127.0.0.1 2222 && break; sleep 1; done
sleep 1
echo "authorised 3 keys in $container"
