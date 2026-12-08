#!/usr/bin/env bash
# ============================================================================
# build_makeself.sh — Build self-extracting .run installer via makeself
#
# Usage:
#   ./scripts/build_makeself.sh
#   SSHM_BIN=/path/to/sshm ./scripts/build_makeself.sh
# ============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(dirname "$SCRIPT_DIR")"

VERSION=$(cat "${PROJECT_ROOT}/VERSION" 2>/dev/null || echo "0.5.5")
HOST_ARCH="$(uname -m)"
BUILD_DIR="${PROJECT_ROOT}/build/makeself"
PAYLOAD_DIR="${BUILD_DIR}/payload"
OUTPUT_FILE="${PROJECT_ROOT}/ssh-manager-${VERSION}-${HOST_ARCH}.run"

SSHM_BIN="${SSHM_BIN:-${PROJECT_ROOT}/target/release/sshm}"
if [[ ! -x "$SSHM_BIN" ]]; then
    echo "Building release binary via cargo..."
    (cd "${PROJECT_ROOT}" && cargo build --release --locked)
fi
if [[ ! -x "$SSHM_BIN" ]]; then
    echo "Error: compiled binary not found at $SSHM_BIN" >&2
    exit 1
fi

rm -rf "${BUILD_DIR}" 2>/dev/null || true
mkdir -p "${PAYLOAD_DIR}/bin" "${PAYLOAD_DIR}/conf" "${PAYLOAD_DIR}/doc" "${PAYLOAD_DIR}/completions"

cp "${SSHM_BIN}" "${PAYLOAD_DIR}/bin/sshm"
cp "${PROJECT_ROOT}/conf/config.yaml" "${PAYLOAD_DIR}/conf/config.yaml"
cp "${PROJECT_ROOT}/VERSION" "${PAYLOAD_DIR}/VERSION"
cp "${PROJECT_ROOT}/completions/sshm.bash" "${PAYLOAD_DIR}/completions/sshm.bash"
cp "${PROJECT_ROOT}/completions/_sshm" "${PAYLOAD_DIR}/completions/_sshm"
cp "${PROJECT_ROOT}/completions/sshm.fish" "${PAYLOAD_DIR}/completions/sshm.fish"
cp "${PROJECT_ROOT}/doc/sshm.1" "${PAYLOAD_DIR}/doc/sshm.1"
[ -f "${PROJECT_ROOT}/README.md" ] && cp "${PROJECT_ROOT}/README.md" "${PAYLOAD_DIR}/doc/README.md"

cat > "${PAYLOAD_DIR}/install.sh" << 'EOF'
#!/usr/bin/env bash
set -euo pipefail

INSTALL_BIN="/usr/local/bin/sshm"
INSTALL_CONF_DIR="/etc/ssh-manager"
INSTALL_DOC_DIR="/usr/local/share/doc/ssh-manager"
INSTALL_SHARE_DIR="/usr/local/share/ssh-manager"

echo "Installing SSH Manager..."
if [ "$(id -u)" -ne 0 ]; then
    echo "Error: This script must be run as root." >&2
    exit 1
fi

mkdir -p "$(dirname "${INSTALL_BIN}")" "${INSTALL_CONF_DIR}" "${INSTALL_DOC_DIR}" "${INSTALL_SHARE_DIR}"
cp bin/sshm "${INSTALL_BIN}"
chmod 755 "${INSTALL_BIN}"
cp VERSION "${INSTALL_SHARE_DIR}/VERSION"
chmod 644 "${INSTALL_SHARE_DIR}/VERSION"

if [ -f completions/sshm.bash ]; then
    mkdir -p /usr/share/bash-completion/completions
    cp completions/sshm.bash /usr/share/bash-completion/completions/sshm
    chmod 644 /usr/share/bash-completion/completions/sshm
fi
if [ -f completions/_sshm ]; then
    mkdir -p /usr/share/zsh/site-functions
    cp completions/_sshm /usr/share/zsh/site-functions/_sshm
    chmod 644 /usr/share/zsh/site-functions/_sshm
fi
if [ -f completions/sshm.fish ]; then
    mkdir -p /usr/share/fish/vendor_completions.d
    cp completions/sshm.fish /usr/share/fish/vendor_completions.d/sshm.fish
    chmod 644 /usr/share/fish/vendor_completions.d/sshm.fish
fi
if [ -f doc/sshm.1 ]; then
    mkdir -p /usr/local/share/man/man1
    cp doc/sshm.1 /usr/local/share/man/man1/sshm.1
    chmod 644 /usr/local/share/man/man1/sshm.1
fi

if [ ! -f "${INSTALL_CONF_DIR}/config.yaml" ]; then
    cp conf/config.yaml "${INSTALL_CONF_DIR}/config.yaml"
    chmod 644 "${INSTALL_CONF_DIR}/config.yaml"
fi
cp conf/config.yaml "${INSTALL_CONF_DIR}/config.yaml.default"
chmod 644 "${INSTALL_CONF_DIR}/config.yaml.default"
cp -r doc/* "${INSTALL_DOC_DIR}/"

cat > /usr/local/bin/sshm-uninstall << UNINSTALL_EOF
#!/usr/bin/env bash
if [ "\$(id -u)" -ne 0 ]; then
    echo "Please run as root." >&2
    exit 1
fi
rm -f ${INSTALL_BIN}
rm -f ${INSTALL_SHARE_DIR}/VERSION
rmdir ${INSTALL_SHARE_DIR} 2>/dev/null || true
rm -f /usr/share/bash-completion/completions/sshm
rm -f /usr/share/zsh/site-functions/_sshm
rm -f /usr/share/fish/vendor_completions.d/sshm.fish
rm -f /usr/local/share/man/man1/sshm.1
rm -rf ${INSTALL_DOC_DIR}
rm -f /usr/local/bin/sshm-uninstall
echo "SSH Manager uninstalled."
UNINSTALL_EOF
chmod 755 /usr/local/bin/sshm-uninstall

echo "Installation Complete! Run 'sshm' to start."
EOF

chmod +x "${PAYLOAD_DIR}/install.sh" "${PAYLOAD_DIR}/bin/sshm"

makeself --notemp \
    "${PAYLOAD_DIR}" \
    "${OUTPUT_FILE}" \
    "SSH Manager v${VERSION} Installer" \
    ./install.sh

echo "Successfully created: ${OUTPUT_FILE}"
