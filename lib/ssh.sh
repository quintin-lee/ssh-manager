#!/usr/bin/env bash
# ============================================================================
# ssh.sh — SSH connection and credential handling
#
# Resolves credentials (password from plaintext or env var), expands tilde in
# key paths, and delegates to expect-based auto-login via ssh_connect.tcl.
#
# Key functions:
#   _sshm_resolve_pass   — resolve password literal / (env:VAR) / ${VAR}
#   _sshm_expand_path    — expand leading ~ to $HOME
#   ssh_connect          — run expect to automate SSH login
#
# Auth types: pass (password), key (SSH key)
# ============================================================================

_sshm_resolve_pass() {
    local val="$1"
    if [[ "$val" =~ ^\(env:([A-Za-z_][A-Za-z0-9_]*)\)$ ]]; then
        echo "${!BASH_REMATCH[1]}"
    elif [[ "$val" =~ ^\$\{([A-Za-z_][A-Za-z0-9_]*)\}$ ]]; then
        echo "${!BASH_REMATCH[1]}"
    else
        echo "$val"
    fi
}

_sshm_expand_path() {
    local p="$1"
    # shellcheck disable=SC2088
    case "$p" in
        '~')  printf '%s' "$HOME" ;;
        '~/'*) printf '%s/%s' "$HOME" "${p:2}" ;;
        *)    printf '%s' "$p" ;;
    esac
}

_find_tcl_helper() {
    local dir
    for dir in "${_SSHM_LIB_DIR:-}" "${SCRIPT_DIR:-}/../lib" "/usr/local/lib" "/usr/share/ssh-manager" "/usr/local/share/ssh-manager"; do
        if [[ -n "$dir" && -f "${dir}/ssh_connect.tcl" ]]; then
            printf '%s' "${dir}/ssh_connect.tcl"
            return 0
        fi
    done
    return 1
}

ssh_connect() {
    local id="$1"
    read_node_info "$_SSHM_CONF" "$id"

    if [[ -z "${NODE_HOST:-}" ]]; then
        _echo "${RED}无效 ID: $id (未找到节点)${RESET}"
        sleep 1
        return 1
    fi

    _echo "${YELLOW}>>> 连接中: ${NODE_NAME:-$NODE_HOST} (${NODE_HOST})...${RESET}"

    local resolved_pass resolved_key
    resolved_pass=$(_sshm_resolve_pass "${NODE_PASS:-}")
    resolved_key=$(_sshm_expand_path "${NODE_KEYPATH:-}")

    export SSH_PASS="$resolved_pass"
    export SSH_KEY="$resolved_key"
    export SSH_HOST="$NODE_HOST"
    # shellcheck disable=SC2153
    export SSH_PORT="${NODE_PORT:-22}"
    export SSH_USER="${NODE_USER:-root}"
    export SSH_TYPE="${NODE_TYPE:-pass}"

    local tcl_path
    tcl_path=$(_find_tcl_helper) || _die "Error: ssh_connect.tcl not found. Please reinstall ssh-manager."

    local saved_stty
    saved_stty=$(stty -g 2>/dev/null || true)

    local exit_code=0
    expect -f "$tcl_path"
    exit_code=$?

    # Restore terminal state after expect interact
    if [[ -n "$saved_stty" ]]; then
        stty "$saved_stty" 2>/dev/null || stty sane 2>/dev/null || true
    else
        stty sane 2>/dev/null || true
    fi

    unset SSH_PASS SSH_KEY SSH_HOST SSH_PORT SSH_USER SSH_TYPE
    return $exit_code
}
