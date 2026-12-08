#!/usr/bin/env bash
# ============================================================================
# ci-check.sh — Unified lint, syntax, version, and unit test runner
#
# Usage:
#   ./scripts/ci-check.sh           # Full CI mode (requires bats + shellcheck)
#   ./scripts/ci-check.sh --quick   # Pre-commit mode (skips bats if not installed)
# ============================================================================

set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"

QUICK_MODE=0
if [[ "${1:-}" == "--quick" ]]; then
    QUICK_MODE=1
fi

echo "==> [1/4] Syntax check (bash -n)"
bash -n bin/sshm.sh
for f in scripts/*.sh lib/*.sh completions/sshm.bash; do
    bash -n "$f"
done
if [[ -f .githooks/pre-commit ]]; then
    bash -n .githooks/pre-commit
fi
echo "    OK"

echo "==> [2/4] ShellCheck"
if command -v shellcheck >/dev/null 2>&1; then
    shell_files=(bin/sshm.sh scripts/*.sh lib/*.sh completions/sshm.bash)
    [[ -f .githooks/pre-commit ]] && shell_files+=(.githooks/pre-commit)
    shellcheck "${shell_files[@]}"
    echo "    OK"
else
    if [[ $QUICK_MODE -eq 1 ]]; then
        echo "    SKIP: shellcheck not installed"
    else
        echo "ERROR: shellcheck is required in CI mode" >&2
        exit 1
    fi
fi

echo "==> [3/4] Version consistency"
VERSION_FILE=$(cat VERSION)
if [[ ! "$VERSION_FILE" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "ERROR: invalid VERSION format: $VERSION_FILE" >&2
    exit 1
fi
CLI_VERSION=$(bash bin/sshm.sh --version)
if [[ "$CLI_VERSION" != "SSH Manager v${VERSION_FILE}" ]]; then
    echo "ERROR: version mismatch: expected 'SSH Manager v${VERSION_FILE}', got '$CLI_VERSION'" >&2
    exit 1
fi
echo "    OK (${CLI_VERSION})"

echo "==> [4/4] Bats tests"
if command -v bats >/dev/null 2>&1; then
    bats tests/
elif [[ $QUICK_MODE -eq 1 ]]; then
    echo "    SKIP: bats not installed"
else
    echo "ERROR: bats is required in CI mode" >&2
    exit 1
fi
