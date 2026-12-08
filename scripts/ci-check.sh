#!/usr/bin/env bash
# ============================================================================
# ci-check.sh — Unified Rust & shell CI verification runner
#
# Usage:
#   ./scripts/ci-check.sh           # Full CI mode
#   ./scripts/ci-check.sh --quick   # Pre-commit mode
# ============================================================================

set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"

QUICK_MODE=0
if [[ "${1:-}" == "--quick" ]]; then
    QUICK_MODE=1
fi

echo "==> [1/5] Shell script syntax & ShellCheck"
sh_files=(scripts/*.sh completions/sshm.bash)
for f in "${sh_files[@]}"; do
    bash -n "$f"
done
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck "${sh_files[@]}"
    echo "    OK"
elif [[ $QUICK_MODE -eq 1 ]]; then
    echo "    SKIP: shellcheck not installed"
else
    echo "ERROR: shellcheck is required in CI mode" >&2
    exit 1
fi

echo "==> [2/5] Rust formatting (cargo fmt --check)"
cargo fmt --check
echo "    OK"

echo "==> [3/5] Rust clippy (cargo clippy --all-targets -- -D warnings)"
if [[ $QUICK_MODE -eq 1 ]]; then
    cargo clippy --offline --all-targets -- -D warnings 2>/dev/null || cargo clippy --all-targets -- -D warnings
else
    cargo clippy --all-targets -- -D warnings
fi
echo "    OK"

echo "==> [4/5] Rust tests & version consistency"
VERSION_FILE=$(cat VERSION)
if [[ ! "$VERSION_FILE" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "ERROR: invalid VERSION format: $VERSION_FILE" >&2
    exit 1
fi
if [[ $QUICK_MODE -eq 1 ]]; then
    cargo test --offline --lib 2>/dev/null || cargo test --lib
else
    cargo test
    cargo build --release
    CLI_VERSION=$(./target/release/sshm --version)
    if [[ "$CLI_VERSION" != "SSH Manager v${VERSION_FILE}" ]]; then
        echo "ERROR: version mismatch: expected 'SSH Manager v${VERSION_FILE}', got '$CLI_VERSION'" >&2
        exit 1
    fi
fi
echo "    OK (v${VERSION_FILE})"

echo "==> [5/5] Bats CLI black-box tests"
if [[ $QUICK_MODE -eq 1 ]]; then
    echo "    SKIP: quick mode"
elif command -v bats >/dev/null 2>&1; then
    SSHM_BIN="${PROJECT_ROOT}/target/release/sshm" bats tests/
else
    echo "    SKIP: bats not installed"
fi
