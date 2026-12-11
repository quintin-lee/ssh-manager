#!/usr/bin/env bash
# ============================================================================
# verify-install.sh — Post-install smoke & CLI verification for packaged builds
#
# Usage:
#   ./scripts/verify-install.sh [--skip-fish] [--skip-man]
# ============================================================================

set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION_FILE=$(cat "${PROJECT_ROOT}/VERSION")
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT

echo "=== Verifying CLI binary ==="
[[ "$(sshm --version)" == "SSH Manager v${VERSION_FILE}" ]]
sshm --help >/dev/null

cat > "${TMP_DIR}/test-config.yaml" << 'EOF'
nodes:
  - name: web-1
    group: Prod
    host: 127.0.0.1
    port: 22
    user: admin
    type: pass
    pass: "secret"
    keypath: ""
    tags: "web,prod"
EOF

sshm --config "${TMP_DIR}/test-config.yaml" --validate
json_out=$(sshm --config "${TMP_DIR}/test-config.yaml" --list --format json)
grep -q '"name":"web-1"' <<< "$json_out"
if command -v python3 >/dev/null 2>&1; then
    printf '%s\n' "$json_out" | python3 -m json.tool >/dev/null
fi

cat > "${TMP_DIR}/ssh_config" << 'EOF'
Host demo
    HostName 10.0.0.10
    Port 2222
    User tester
EOF
echo "nodes:" > "${TMP_DIR}/imported.yaml"
sshm --config "${TMP_DIR}/imported.yaml" --import-ssh-config "${TMP_DIR}/ssh_config"
sshm --config "${TMP_DIR}/imported.yaml" --export-ssh-config > "${TMP_DIR}/exported"
grep -q "User tester" "${TMP_DIR}/exported"
echo "CLI checks: OK"

echo "=== Verifying completions & manpage ==="
test -f /usr/share/bash-completion/completions/sshm && echo "bash completion: OK"
test -f /usr/share/zsh/site-functions/_sshm && echo "zsh completion: OK"
test -f /usr/share/fish/vendor_completions.d/sshm.fish && echo "fish completion: OK"
if [[ -f /usr/share/man/man1/sshm.1 || -f /usr/share/man/man1/sshm.1.gz \
      || -f /usr/local/share/man/man1/sshm.1 || -f /usr/local/share/man/man1/sshm.1.gz ]]; then
    echo "man page: OK"
else
    echo "ERROR: man page sshm.1 not found" >&2
    exit 1
fi
