#!/usr/bin/env bash
# ============================================================================
# install.sh — Install ssh-manager binary, completions, manpage, and config
#
# Usage:
#   sudo ./install.sh [--help|--uninstall]
# ============================================================================

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

log_info()    { echo -e "${BLUE}[INFO]${NC} $1"; }
log_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }
log_warn()    { echo -e "${YELLOW}[WARNING]${NC} $1"; }
log_error()   { echo -e "${RED}[ERROR]${NC} $1" >&2; }

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -f "${SCRIPT_DIR}/bin/sshm" || -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
    SRC_ROOT="${SCRIPT_DIR}"
elif [[ -f "${SCRIPT_DIR}/../Cargo.toml" || -f "${SCRIPT_DIR}/../bin/sshm" ]]; then
    SRC_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
else
    SRC_ROOT="$(pwd)"
fi

VERSION=$(cat "${SRC_ROOT}/VERSION" 2>/dev/null || echo "1.0.0")
PKG_NAME="ssh-manager"

BIN_PATH="${INSTALL_PATH:-/usr/local/bin/sshm}"
CONF_DIR="${CONFIG_DIR:-/etc/ssh-manager}"
DOC_PATH="${DOC_DIR:-/usr/local/share/doc/$PKG_NAME}"
LICENSE_PATH="${LICENSE_DIR:-/usr/local/share/licenses/$PKG_NAME}"
SHARE_PATH="${LIB_DIR:-/usr/local/share/ssh-manager}"
CONF_TEMPLATE_PATH="$CONF_DIR/config.yaml.example"
UNINSTALL_BIN="/usr/local/bin/sshm-uninstall"
UNINSTALL_ALIAS="/usr/local/bin/ssh-manager-uninstall"

case "${1:-}" in
    --help|-h)
        echo "Usage: sudo $0 [--help|--uninstall]"
        echo "  --help, -h     显示安装脚本帮助"
        echo "  --uninstall    卸载已安装的 ssh-manager"
        exit 0
        ;;
    --uninstall)
        if [[ "$(id -u)" -ne 0 ]]; then
            log_error "需要以 root 权限运行（使用 sudo）"
            exit 1
        fi
        if [[ -x "$UNINSTALL_BIN" ]]; then
            exec "$UNINSTALL_BIN"
        else
            log_error "未找到卸载脚本: $UNINSTALL_BIN"
            exit 1
        fi
        ;;
esac

if [ "$(id -u)" -ne 0 ]; then
    log_error "需要以 root 权限运行（使用 sudo）"
    exit 1
fi

cd "$SRC_ROOT"

BIN_SRC=""
if [[ -x "bin/sshm" ]]; then
    BIN_SRC="bin/sshm"
elif [[ -x "target/release/sshm" ]]; then
    BIN_SRC="target/release/sshm"
elif [[ -f "Cargo.toml" ]] && command -v cargo >/dev/null 2>&1; then
    log_info "未发现预编译二进制，正在使用 cargo build --release 编译..."
    cargo build --release --locked
    BIN_SRC="target/release/sshm"
fi

if [[ -z "$BIN_SRC" || ! -x "$BIN_SRC" ]]; then
    log_error "未找到可执行文件 bin/sshm 或 target/release/sshm"
    exit 1
fi

if [[ -f "$BIN_PATH" ]]; then
    log_warn "检测到现有安装，备份到 $BIN_PATH.bak"
    cp "$BIN_PATH" "$BIN_PATH.bak.$(date +%Y%m%d_%H%M%S)" 2>/dev/null || true
fi

mkdir -p "$(dirname "$BIN_PATH")" "$CONF_DIR" "$DOC_PATH" "$LICENSE_PATH" "$SHARE_PATH"
cp "$BIN_SRC" "$BIN_PATH"
chmod 755 "$BIN_PATH"
log_success "主程序已安装到 $BIN_PATH"

cp VERSION "$SHARE_PATH/VERSION" 2>/dev/null && chmod 644 "$SHARE_PATH/VERSION" || true

if [ -f "completions/sshm.bash" ]; then
    mkdir -p /usr/share/bash-completion/completions
    cp completions/sshm.bash /usr/share/bash-completion/completions/sshm
    chmod 644 /usr/share/bash-completion/completions/sshm
fi
if [ -f "completions/_sshm" ]; then
    mkdir -p /usr/share/zsh/site-functions
    cp completions/_sshm /usr/share/zsh/site-functions/_sshm
    chmod 644 /usr/share/zsh/site-functions/_sshm
fi
if [ -f "completions/sshm.fish" ]; then
    mkdir -p /usr/share/fish/vendor_completions.d
    cp completions/sshm.fish /usr/share/fish/vendor_completions.d/sshm.fish
    chmod 644 /usr/share/fish/vendor_completions.d/sshm.fish
fi
if [ -f "doc/sshm.1" ]; then
    mkdir -p /usr/local/share/man/man1
    cp doc/sshm.1 /usr/local/share/man/man1/sshm.1
    chmod 644 /usr/local/share/man/man1/sshm.1
fi

if [[ -f "conf/config.yaml" ]]; then
    cp conf/config.yaml "$CONF_TEMPLATE_PATH"
else
    echo "nodes:" > "$CONF_TEMPLATE_PATH"
fi
chmod 644 "$CONF_TEMPLATE_PATH"

cat > "$DOC_PATH/INSTALL_NOTES" << EOF
SSH Manager $VERSION 安装说明
=============================
1. 运行命令：sshm
2. 默认配置路径：~/.config/ssh-manager/config.yaml（自动创建）
3. 系统配置模板：$CONF_TEMPLATE_PATH
4. 卸载命令：sudo sshm-uninstall
EOF

if [[ -f "LICENSE" ]]; then
    cp LICENSE "$LICENSE_PATH/LICENSE"
    chmod 644 "$LICENSE_PATH/LICENSE"
fi

cat > "$UNINSTALL_BIN" << EOF
#!/usr/bin/env bash
set -euo pipefail
BIN_PATH="${BIN_PATH}"
CONF_DIR="${CONF_DIR}"
DOC_PATH="${DOC_PATH}"
LICENSE_PATH="${LICENSE_PATH}"
SHARE_PATH="${SHARE_PATH}"
UNINSTALL_BIN="${UNINSTALL_BIN}"
UNINSTALL_ALIAS="${UNINSTALL_ALIAS}"
EOF
cat >> "$UNINSTALL_BIN" << 'EOF'
if [ "$(id -u)" -ne 0 ]; then
    echo "错误：需要以 root 权限运行" >&2
    exit 1
fi
read -r -p "确定要卸载 SSH Manager 吗？(y/N): " confirm || confirm="n"
if [[ ! "$confirm" =~ ^[Yy]$ ]]; then
    echo "取消卸载"
    exit 0
fi
rm -f "$BIN_PATH" "$UNINSTALL_ALIAS" "$UNINSTALL_BIN"
rm -f "$SHARE_PATH/VERSION"
rmdir "$SHARE_PATH" 2>/dev/null || true
rm -f /usr/share/bash-completion/completions/sshm /usr/share/zsh/site-functions/_sshm /usr/share/fish/vendor_completions.d/sshm.fish /usr/local/share/man/man1/sshm.1
rmdir "$CONF_DIR" 2>/dev/null || true
rm -rf "$DOC_PATH" "$LICENSE_PATH"
echo "SSH Manager 已成功卸载"
EOF
chmod 755 "$UNINSTALL_BIN"
ln -sf "$UNINSTALL_BIN" "$UNINSTALL_ALIAS" 2>/dev/null || true

log_success "=== 安装完成 ($VERSION) ==="
