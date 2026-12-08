#!/usr/bin/env bash
# ============================================================================
# config.sh — Configuration file loading and path resolution
#
# Resolves the config file path using a priority chain:
#   1. --config <path> CLI argument  (via _SSHM_CONF_ARG)
#   2. SSH_MANAGER_CONFIG env var
#   3. ~/.config/ssh-manager/config.yaml
#   4. /etc/ssh-manager/config.yaml
#   5. ./config.yaml (CWD fallback)
#
# Also loads VERSION from repo tree or system install paths.
# Exports: _SSHM_CONF, VERSION (global variables)
# ============================================================================

if [[ -z "${SCRIPT_DIR:-}" ]]; then
    SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi
VERSION=$(cat "${SCRIPT_DIR}/../VERSION" 2>/dev/null || cat "/usr/local/share/ssh-manager/VERSION" 2>/dev/null || cat "/usr/share/ssh-manager/VERSION" 2>/dev/null || true)
if [[ -z "$VERSION" ]]; then
    _die "Error: VERSION file not found. Checked: ${SCRIPT_DIR}/../VERSION, /usr/local/share/ssh-manager/VERSION, /usr/share/ssh-manager/VERSION"
fi

_SSHM_CONF="${_SSHM_CONF:-}"
_SSHM_CONF_ARG="${_SSHM_CONF_ARG:-}"

_backup_config() {
    if [[ -f "$_SSHM_CONF" ]]; then
        local bak_ts bak_file
        bak_ts=$(date +%s)
        bak_file="${_SSHM_CONF}.bak.${bak_ts}"
        if cp "$_SSHM_CONF" "$bak_file" 2>/dev/null; then
            chmod 600 "$bak_file" 2>/dev/null || true
        fi
        # Keep only the 5 most recent backups to avoid unbounded accumulation
        local -a baks=()
        local f
        for f in "${_SSHM_CONF}.bak."*; do
            [[ -f "$f" ]] && baks+=("$f")
        done
        if (( ${#baks[@]} > 5 )); then
            local old_bak
            while IFS= read -r old_bak; do
                [[ -n "$old_bak" ]] && rm -f "$old_bak" 2>/dev/null || true
            done < <(printf '%s\n' "${baks[@]}" | sort -r | tail -n +6)
        fi
    fi
}

# Find the highest-priority existing config file without creating anything.
_find_existing_config() {
    local user_conf="${HOME}/.config/ssh-manager/config.yaml"
    if [[ -n "${_SSHM_CONF_ARG:-}" ]]; then
        echo "$_SSHM_CONF_ARG"
    elif [[ -n "${SSH_MANAGER_CONFIG:-}" ]]; then
        echo "$SSH_MANAGER_CONFIG"
    elif [[ -f "$user_conf" ]]; then
        echo "$user_conf"
    elif [[ -f "/etc/ssh-manager/config.yaml" ]]; then
        echo "/etc/ssh-manager/config.yaml"
    elif [[ -f "./config.yaml" ]]; then
        echo "./config.yaml"
    else
        echo ""
    fi
}

_resolve_config() {
    local user_conf="${HOME}/.config/ssh-manager/config.yaml"
    local user_conf_dir
    user_conf_dir="$(dirname "$user_conf")"
    local explicit_conf=0

    if [[ -n "${_SSHM_CONF_ARG:-}" ]]; then
        _SSHM_CONF="$_SSHM_CONF_ARG"
        explicit_conf=1
    elif [[ -n "${SSH_MANAGER_CONFIG:-}" ]]; then
        _SSHM_CONF="$SSH_MANAGER_CONFIG"
        explicit_conf=1
    elif [[ -f "$user_conf" ]]; then
        _SSHM_CONF="$user_conf"
    elif [[ -f "/etc/ssh-manager/config.yaml" ]]; then
        _SSHM_CONF="/etc/ssh-manager/config.yaml"
    elif [[ -f "./config.yaml" ]]; then
        _SSHM_CONF="./config.yaml"
    else
        _SSHM_CONF="$user_conf"
    fi

    if [[ ! -d "$user_conf_dir" ]]; then
        mkdir -p "$user_conf_dir" 2>/dev/null || true
    fi

    local conf_dir
    conf_dir=$(dirname "$_SSHM_CONF")

    if [[ "$explicit_conf" -eq 0 && "$_SSHM_CONF" == /etc/* ]]; then
        if [[ -f "$_SSHM_CONF" ]]; then
            if [[ ! -r "$_SSHM_CONF" ]]; then
                _die "错误：系统配置文件 $_SSHM_CONF 不可读"
            fi
            if [[ ! -f "$user_conf" ]]; then
                if cp "$_SSHM_CONF" "$user_conf" 2>/dev/null; then
                    chmod 600 "$user_conf" 2>/dev/null || true
                    _echo "${GREEN}已复制系统配置到个人目录: $user_conf${RESET}"
                    _SSHM_CONF="$user_conf"
                else
                    _echo "${YELLOW}使用只读的系统配置文件（无法保存更改）${RESET}"
                    if ! grep -q "^nodes:" "$_SSHM_CONF" 2>/dev/null; then
                        _die "错误：系统配置文件缺少 nodes: 头部，请检查配置"
                    fi
                fi
            else
                _SSHM_CONF="$user_conf"
            fi
        else
            mkdir -p "$user_conf_dir"
            touch "$user_conf"
            chmod 600 "$user_conf"
            _SSHM_CONF="$user_conf"
            echo "nodes:" >"$_SSHM_CONF"
            _echo "${YELLOW}已创建个人配置文件: $_SSHM_CONF${RESET}"
        fi
    else
        if [[ ! -f "$_SSHM_CONF" ]]; then
            if [[ ! -w "$conf_dir" ]]; then
                if [[ "$explicit_conf" -eq 0 && -w "$user_conf_dir" ]]; then
                    _SSHM_CONF="$user_conf"
                else
                    _die "错误：目录 $conf_dir 不可写"
                fi
            fi
            mkdir -p "$(dirname "$_SSHM_CONF")" 2>/dev/null || true
            echo "nodes:" >"$_SSHM_CONF"
            chmod 600 "$_SSHM_CONF" 2>/dev/null || true
            _echo "${YELLOW}已创建默认配置文件: $_SSHM_CONF${RESET}"
        elif [[ ! -r "$_SSHM_CONF" ]]; then
            _die "错误：配置文件 $_SSHM_CONF 不可读"
        fi
    fi
}

_setup_config_permissions() {
    if [[ ! -f "$_SSHM_CONF" ]]; then
        return
    fi

    local file_owner
    file_owner=$(stat -c "%U" "$_SSHM_CONF" 2>/dev/null || stat -f "%Su" "$_SSHM_CONF" 2>/dev/null)
    local current_user
    current_user=$(whoami)

    if [[ "$_SSHM_CONF" == /etc/* ]]; then
        if [[ "$current_user" != "root" ]]; then
            _echo "${YELLOW}提示：配置文件位于 /etc 目录，普通用户无法设置 600 权限，请以 root 身份运行或忽略此提示${RESET}"
        else
            if chmod 600 "$_SSHM_CONF"; then
                _echo "${GREEN}已将 /etc 目录下的配置文件权限设置为 600${RESET}"
            else
                _echo "${RED}错误：root 用户也无法设置 /etc 目录下配置文件的权限为 600${RESET}"
            fi
        fi
    else
        if [[ "$file_owner" == "$current_user" ]]; then
            if ! chmod 600 "$_SSHM_CONF"; then
                _echo "${YELLOW}警告：无法设置配置文件权限为 600${RESET}"
            fi
        else
            _echo "${YELLOW}提示：配置文件 $_SSHM_CONF 不属于当前用户 $current_user，无法设置 600 权限${RESET}"
        fi
    fi
}

_check_dependencies() {
    local missing_tools=()
    for tool in ssh expect sed awk ping base64; do
        command -v "$tool" &>/dev/null || missing_tools+=("$tool")
    done
    if [[ ${#missing_tools[@]} -gt 0 ]]; then
        _die "缺少依赖: ${missing_tools[*]}"
    fi
}

init_env() {
    _resolve_config
    _setup_config_permissions
    _check_dependencies
}
