#!/usr/bin/env bash
# ============================================================================
# sshm — SSH Manager main entry point
#
# Sources all lib modules, parses CLI options, then launches either the
# interactive TUI or executes a single-shot command.
#
# Load order:
#   yaml_parser → yaml_ops → config → util → ssh → node_cmd → tui
#
# Flow:
#   1. Source lib modules from repo tree or system paths
#   2. Parse CLI flags (--help, --version, --config, --validate, etc.)
#   3. Launch TUI (interactive mode) or run CLI command
#
# Author: quintin
# Date: 2026-01-10
# Version: read from VERSION file at runtime
# ============================================================================

set -o pipefail

# shellcheck disable=SC1090
_echo() { printf '%b\n' "$*"; }
_die()  { _echo "${RED}$*${RESET}" >&2; exit 1; }

_require_bash4() {
    if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 2) )); then
        _die "Bash 4.2+ required (current: ${BASH_VERSION}). Install with: brew install bash"
    fi
}

_require_bash4

sed_i() {
    if [[ "$(uname)" == "Darwin" ]]; then
        sed -i '' "$@"
    else
        sed -i "$@"
    fi
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

_SSHM_LIB_DIR=""

# shellcheck disable=SC1090
_source_lib() {
    local name="$1"
    local dir
    for dir in "${SCRIPT_DIR}/../lib" "/usr/local/lib" "/usr/share/ssh-manager" "/usr/local/share/ssh-manager"; do
        if [[ -f "${dir}/${name}.sh" ]]; then
            [[ -z "$_SSHM_LIB_DIR" ]] && _SSHM_LIB_DIR="$dir"
            source "${dir}/${name}.sh"
            return 0
        fi
    done
    _die "Error: ${name}.sh not found. Please reinstall ssh-manager."
}

_source_lib yaml_parser
_source_lib yaml_ops
_source_lib config
_source_lib util
_source_lib ssh
_source_lib node_cmd
_source_lib tui

_SSHM_CONF_ARG=""
_SSHM_CONF="${SSH_MANAGER_CONFIG:-}"
_SSHM_LIST_MODE=0
_SSHM_LIST_FORMAT="text"

# Helper: handle --validate without auto-creating missing config files
_cmd_validate() {
    local target=""
    if [[ -n "$_SSHM_CONF_ARG" ]]; then
        target="$_SSHM_CONF_ARG"
    elif [[ -n "${SSH_MANAGER_CONFIG:-}" ]]; then
        target="$SSH_MANAGER_CONFIG"
    else
        target=$(_find_existing_config)
    fi

    if [[ -z "$target" || ! -f "$target" ]]; then
        _echo "${RED}配置文件不存在: ${target:-~/.config/ssh-manager/config.yaml}${RESET}"
        exit 1
    fi
    if [[ ! -r "$target" ]]; then
        _echo "${RED}配置文件不可读: $target${RESET}"
        exit 1
    fi
    _check_dependencies
    if ! grep -q "^nodes:" "$target" 2>/dev/null; then
        _echo "${RED}配置缺少 nodes: 头部${RESET}"
        exit 1
    fi
    get_all_nodes "$target" "" ""
    _echo "${GREEN}配置有效: ${#NODES_ARRAY[@]} 个节点${RESET}"
    exit 0
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --help|-h)
            echo "SSH Manager v${VERSION} - SSH connection management tool"
            echo ""
            echo "Usage:"
            echo "  sshm [keyword]        Search & connect directly"
            echo "  sshm                   Interactive mode (arrow keys, real-time filter)"
            echo ""
            echo "Options:"
            echo "  --help, -h            Show this help message"
            echo "  --version, -v         Show version information"
            echo "  --config <path>       Use specified config file"
            echo "  --validate            Validate config file syntax"
            echo "  --import-ssh-config f Import Host entries from SSH config"
            echo "  --export-ssh-config   Export nodes to SSH config format"
            echo "  --list                List nodes (use --format json for machine-readable output)"
            echo "  --format <fmt>        Output format: text (default), json"
            echo ""
            echo "Interactive keys:"
            echo "  ↑↓ / g G Navigate   Enter / 1-9 Connect   type Filter (ESC clear)"
            echo "  a Add    e Edit     d Delete   u Undo     p Preview"
            echo "  s Sort   r Recent   t Theme    x Export   i Import"
            echo "  h Help   q Quit"
            echo ""
            echo "Environment:"
            echo "  SSH_MANAGER_CONFIG    Path to config file"
            exit 0
            ;;
        --version|-v)
            echo "SSH Manager v${VERSION}"
            exit 0
            ;;
        --config)
            shift
            if [[ -n "${1:-}" ]]; then
                _SSHM_CONF_ARG="$1"
                export SSH_MANAGER_CONFIG="$1"
                _SSHM_CONF="$1"
                shift
            else
                _die "Error: --config requires a path argument"
            fi
            ;;
        --validate)
            _cmd_validate
            ;;
        --import-ssh-config)
            shift
            _ssh_conf="${1:-${HOME}/.ssh/config}"
            [[ $# -gt 0 ]] && shift
            if [[ ! -f "$_ssh_conf" ]]; then
                _die "SSH config not found: $_ssh_conf"
            fi
            init_env
            get_all_nodes "$_SSHM_CONF" "" ""
            declare -A _existing_names=()
            for _node in "${NODES_ARRAY[@]}"; do
                IFS='|' read -r _ _en _ _ _ _ _ <<<"$_node"
                _existing_names["$_en"]=1
            done
            _backup_config
            _count=0 _skipped=0
            _ch="" _cn="" _cp="22" _cu="" _ck=""
            _def_port="22" _def_user="" _def_key="" _in_wildcard=0
            _flush_ssh_import() {
                if [[ $_in_wildcard -eq 1 ]]; then
                    return 0
                fi
                if [[ -n "$_cn" && "$_cn" != *[\*\?]* && -n "$_ch" ]]; then
                    if [[ -n "${_existing_names[$_cn]+x}" ]]; then
                        ((++_skipped))
                        return 0
                    fi
                    local _final_port="${_cp:-${_def_port:-22}}"
                    [[ "$_final_port" =~ ^[0-9]+$ && "$_final_port" -ge 1 && "$_final_port" -le 65535 ]] || _final_port="22"
                    local _final_user="${_cu:-${_def_user:-root}}"
                    local _final_key="${_ck:-${_def_key:-}}"
                    local _atype="pass"
                    [[ -n "$_final_key" ]] && _atype="key"
                    _yaml_append_node "$_SSHM_CONF" "$_cn" "Imported" "$_ch" "$_final_port" "$_final_user" "$_atype" "" "$_final_key" ""
                    _existing_names["$_cn"]=1
                    ((++_count))
                fi
            }
            while IFS= read -r line || [[ -n "$line" ]]; do
                # Strip comments and surrounding whitespace
                line="${line%%#*}"
                line=$(_trim "$line")
                [[ -z "$line" ]] && continue
                _kw="${line%%[[:space:]]*}"
                _val=$(_trim "${line#*"$_kw"}")
                case "${_kw,,}" in
                    host)
                        _flush_ssh_import
                        _cn="${_val%%[[:space:]]*}"
                        _ch="" _cp="" _cu="" _ck=""
                        if [[ "$_cn" == "*" ]]; then
                            _in_wildcard=1
                        else
                            _in_wildcard=0
                        fi
                        ;;
                    hostname)
                        if [[ $_in_wildcard -eq 0 ]]; then
                            _ch="$_val"
                        fi
                        ;;
                    port)
                        if [[ "$_val" =~ ^[0-9]+$ ]]; then
                            if [[ $_in_wildcard -eq 1 ]]; then
                                _def_port="$_val"
                            else
                                _cp="$_val"
                            fi
                        fi
                        ;;
                    user)
                        if [[ $_in_wildcard -eq 1 ]]; then
                            _def_user="$_val"
                        else
                            _cu="$_val"
                        fi
                        ;;
                    identityfile)
                        _val="${_val#\"}"
                        _val="${_val%\"}"
                        if [[ $_in_wildcard -eq 1 ]]; then
                            [[ -z "$_def_key" ]] && _def_key="$_val"
                        else
                            [[ -z "$_ck" ]] && _ck="$_val"
                        fi
                        ;;
                esac
            done <"$_ssh_conf"
            _flush_ssh_import
            if [[ $_count -gt 0 ]]; then
                _echo "${GREEN}从 $_ssh_conf 导入了 ${_count} 个主机${RESET}${_skipped:+ (跳过 ${_skipped} 个重复项)}"
            elif [[ $_skipped -gt 0 ]]; then
                _echo "${YELLOW}所有 ${_skipped} 个主机均已存在，未重复导入${RESET}"
            else
                _echo "${YELLOW}未找到可导入的主机条目${RESET}"
            fi
            exit 0
            ;;
        --export-ssh-config)
            init_env
            get_all_nodes "$_SSHM_CONF" "" ""
            echo "# Generated by ssh-manager"
            for node in "${NODES_ARRAY[@]}"; do
                IFS='|' read -r id _name _group _host _port _type _tags <<<"$node"
                read_node_info "$_SSHM_CONF" "$id"
                echo ""
                echo "Host ${NODE_NAME}"
                echo "    HostName ${NODE_HOST}"
                echo "    Port ${NODE_PORT:-22}"
                [[ -n "${NODE_USER:-}" ]] && echo "    User ${NODE_USER}"
                if [[ "${NODE_TYPE:-}" == "key" && -n "${NODE_KEYPATH:-}" ]]; then
                    echo "    IdentityFile ${NODE_KEYPATH}"
                fi
                [[ -n "${NODE_GROUP:-}" && "${NODE_GROUP}" != "Default" ]] && echo "    # Group: ${NODE_GROUP}"
            done
            exit 0
            ;;
        --list)
            _SSHM_LIST_MODE=1
            shift
            ;;
        --format)
            shift
            if [[ -z "${1:-}" ]]; then
                _die "Error: --format requires an argument (text or json)"
            fi
            case "$1" in
                text|json) _SSHM_LIST_FORMAT="$1" ;;
                *) _die "Error: invalid format '$1'. Supported formats: text, json" ;;
            esac
            shift
            ;;
        *)
            if [[ "$1" == -* ]]; then
                _die "Unknown option: $1. Use --help for usage information."
            fi
            break
            ;;
    esac
done

# Only run the interactive/main path when executed directly, not when
# sourced (e.g. by the test suite), to avoid treating the caller's
# positional arguments as a node keyword or mutating user config.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    if [[ $_SSHM_LIST_MODE -eq 1 ]]; then
        init_env
        get_all_nodes "$_SSHM_CONF" "" ""
        case "$_SSHM_LIST_FORMAT" in
            json)
                echo "["
                first=1
                for node in "${NODES_ARRAY[@]}"; do
                    IFS='|' read -r id name group host port type tags <<<"$node"
                    if [[ $first -eq 0 ]]; then
                        printf ','
                    fi
                    first=0
                    [[ "$port" =~ ^[0-9]+$ ]] || port="22"
                    printf '\n  {"id":%d,"name":"%s","group":"%s","host":"%s","port":%s,"type":"%s","tags":"%s"}' \
                        "$id" \
                        "$(_json_escape "$name")" \
                        "$(_json_escape "$group")" \
                        "$(_json_escape "$host")" \
                        "$port" \
                        "$(_json_escape "$type")" \
                        "$(_json_escape "${tags:-}")"
                done
                echo ""
                echo "]"
                ;;
            *)
                for node in "${NODES_ARRAY[@]}"; do
                    IFS='|' read -r id name group host port type tags <<<"$node"
                    echo "[$id] $name ($host:$port) [$group] [$type]${tags:+ [tags:$tags]}"
                done
                ;;
        esac
        exit 0
    fi

    init_env
    _sshm_load_theme

    if [[ $# -gt 0 ]]; then
        keyword="${1,,}"
        shift
        get_all_nodes "$_SSHM_CONF" "$keyword" ""
        if [[ ${#NODES_ARRAY[@]} -eq 0 ]]; then
            _die "无匹配节点: $keyword"
        elif [[ ${#NODES_ARRAY[@]} -eq 1 ]]; then
            IFS='|' read -r id name group host port type _tags <<<"${NODES_ARRAY[0]}"
            _echo "连接: $name ($host:$port)"
            ssh_connect "$id"
        else
            _echo "${YELLOW}找到 ${#NODES_ARRAY[@]} 个匹配节点:${RESET}"
            for node in "${NODES_ARRAY[@]}"; do
                IFS='|' read -r id name group host port type _tags <<<"$node"
                echo "  [$id] $name ($host:$port) [$group]"
            done
            echo ""
            _echo "请运行 ${GREEN}sshm${RESET} 进入交互界面选择，或输入更精确的关键词"
            exit 1
        fi
        exit 0
    fi

    _interactive_list
fi
