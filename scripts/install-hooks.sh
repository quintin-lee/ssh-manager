#!/usr/bin/env bash
# ============================================================================
# install-hooks.sh — Enable repository-managed Git hooks (.githooks/)
# ============================================================================

set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"

chmod +x .githooks/pre-commit scripts/ci-check.sh scripts/verify-install.sh
git config core.hooksPath .githooks
echo "Git hooks enabled (core.hooksPath=.githooks)"
