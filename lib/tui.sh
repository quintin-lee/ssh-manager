#!/usr/bin/env bash
# ============================================================================
# tui.sh — Terminal UI rendering (the main interactive interface)
#
# Renders the full-screen TUI: node list, preview pane, input forms, bottom
# status bar. Handles keyboard input, filtering, sorting, and selection.
#
# Key functions:
#   _render_list        — draw scrollable node table with column headers
#   _preview_node       — show selected node details in preview pane
#   _init_ping_checks   — batch async ping spawning (runs in background)
#   _poll_ping_results  — poll & reap finished ping jobs
#   _interactive_list   — main event loop
#
# States: LIST (browse), PREVIEW (node details), THEME_PICKER, HELP
# ============================================================================
# Base colors
RED=$'\033[31m'
GREEN=$'\033[32m'
YELLOW=$'\033[33m'
BLUE=$'\033[34m'
MAGENTA=$'\033[35m'
CYAN=$'\033[36m'
WHITE=$'\033[37m'

# Style modifiers
BOLD=$'\033[1m'
DIM=$'\033[2m'
# shellcheck disable=SC2034
UNDERLINE=$'\033[4m'
# shellcheck disable=SC2034
BLINK=$'\033[5m'
# shellcheck disable=SC2034
REVERSE=$'\033[7m'
RESET=$'\033[0m'

# Return proper ANSI escape for a foreground color code.
# Standard codes (30-37, 90-97) use direct \033[Nm format.
# Other codes (256-color palette) need \033[38;5;Nm format.
_fg() {
    local c=$1
    if (( (c >= 30 && c <= 37) || (c >= 90 && c <= 97) )); then
        printf '\033[%sm' "$c"
    else
        printf '\033[38;5;%sm' "$c"
    fi
}

# Return ANSI escape for foreground color + bold attribute.
# Used for BOLD variable and bold-color text.
_bold_fg() {
    local c=$1
    if (( (c >= 30 && c <= 37) || (c >= 90 && c <= 97) )); then
        printf '\033[%s;1m' "$c"
    else
        printf '\033[38;5;%s;1m' "$c"
    fi
}

declare -gA _SSHM_THEMES
# Format: name="fg_red fg_green fg_yellow fg_blue fg_magenta fg_cyan fg_white bold_color label"
_SSHM_THEMES[dark]="31 32 33 94 35 36 37 37 深色"
_SSHM_THEMES[light]="91 92 93 34 95 96 97 97 亮色"
_SSHM_THEMES[ocean]="36 34 37 33 36 34 37 36 海洋"
_SSHM_THEMES[sunset]="31 33 35 33 31 33 37 33 日落"
_SSHM_THEMES[forest]="32 36 33 34 32 36 37 32 森林"
_SSHM_THEMES[monokai]="208 151 228 81 189 117 255 228 Monokai"
_SSHM_THEMES[nord]="94 76 93 80 129 108 218 218 Nord"
_SSHM_THEMES[dracula]="255 121 250 189 255 80 248 255 Dracula"
_SSHM_THEMES[gruvbox]="204 184 180 110 188 143 146 184 Gruvbox"
_SSHM_THEMES[tokyo-night]="73 187 152 122 187 130 219 187 TokyoNight"
_SSHM_THEMES[catppuccin]="243 166 249 111 203 116 230 249 Catppuccin"
_SSHM_THEMES[ayu]="231 185 95 79 127 23 253 231 Ayu"
_SSHM_THEME_NAMES=(dark light ocean sunset forest monokai nord dracula gruvbox tokyo-night catppuccin ayu)
_SSHM_THEME_IDX=0

# Ping cache for async connectivity checks
declare -gA _SSHM_PING_STATUS    # host -> "up"/"down"/"checking"
declare -gA _SSHM_PING_TIME      # host -> epoch seconds
declare -gA _SSHM_PING_PID       # host -> background PID
_SSHM_PING_TTL=30                # cache TTL in seconds
_SSHM_PING_TIMEOUT=2             # ping timeout per host
_SSHM_PING_MAX_JOBS=16           # max concurrent background pings
_SSHM_PING_DIR=""                # lazily initialized temp dir
_SSHM_CONF_DIRTY=0
_SSHM_SORT_DIRTY=0

_ensure_ping_dir() {
    if [[ -z "${_SSHM_PING_DIR:-}" || ! -d "${_SSHM_PING_DIR}" ]]; then
        _SSHM_PING_DIR=$(mktemp -d "${TMPDIR:-/tmp}/ssh-manager-ping.XXXXXX")
    fi
}

_ping_result_file() {
    local host="$1"
    local safe_host="${host//[^A-Za-z0-9._-]/_}"
    printf '%s/%s' "$_SSHM_PING_DIR" "$safe_host"
}

# Background ping checker - writes result atomically to temp file
_ping_bg_check() {
    local host="$1"
    _ensure_ping_dir
    local result_file
    result_file=$(_ping_result_file "$host")
    rm -f "$result_file" "${result_file}.tmp."* 2>/dev/null || true
    _SSHM_PING_STATUS["$host"]="checking"
    _SSHM_PING_TIME["$host"]=$(date +%s)

    (
        local status="down"
        if [[ "$(uname)" == "Darwin" ]]; then
            ping -c 1 -t "$_SSHM_PING_TIMEOUT" "$host" &>/dev/null && status="up"
        else
            ping -c 1 -W "$_SSHM_PING_TIMEOUT" "$host" &>/dev/null && status="up"
        fi
        local tmp_file="${result_file}.tmp.$$"
        printf '%s\n' "$status" >"$tmp_file" && mv -f "$tmp_file" "$result_file"
    ) &
    _SSHM_PING_PID["$host"]=$!
}

# Get cached ping status, trigger async check if stale/missing
_get_ping_status() {
    local host="$1"
    local now
    now=$(date +%s)
    _ensure_ping_dir
    local result_file
    result_file=$(_ping_result_file "$host")

    # Check if cached result file exists and is fresh
    if [[ -f "$result_file" ]]; then
        local cached_status
        cached_status=$(cat "$result_file" 2>/dev/null || echo "")
        local cached_time
        cached_time=$(stat -c %Y "$result_file" 2>/dev/null || stat -f %m "$result_file" 2>/dev/null || echo 0)
        if [[ -n "$cached_status" ]] && (( now - cached_time <= _SSHM_PING_TTL )); then
            _SSHM_PING_STATUS["$host"]="$cached_status"
            _SSHM_PING_TIME["$host"]="$cached_time"
            echo "$cached_status"
            return
        fi
    fi

    # No cache or expired -> trigger background check
    if [[ -n "${_SSHM_PING_PID[$host]:-}" ]] && kill -0 "${_SSHM_PING_PID[$host]}" 2>/dev/null; then
        kill "${_SSHM_PING_PID[$host]}" 2>/dev/null
    fi
    _ping_bg_check "$host"
    _SSHM_PING_STATUS["$host"]="checking"
    _SSHM_PING_TIME["$host"]="$now"
    echo "checking"
}

# Batch-initialize ping checks for all loaded nodes.
# Called once after node parsing, before rendering.
# This decouples ping spawning from per-node render to avoid startup delay.
_init_ping_checks() {
    _ensure_ping_dir
    local now active_jobs=0
    now=$(date +%s)
    local pid
    for pid in "${_SSHM_PING_PID[@]}"; do
        [[ -n "$pid" ]] && ((++active_jobs))
    done

    local -A seen_hosts=()
    for node in "${NODES_ARRAY[@]}"; do
        local host
        IFS='|' read -r _ _ _ host _ _ _ <<<"$node"
        [[ -z "$host" || -n "${seen_hosts[$host]+x}" ]] && continue
        seen_hosts["$host"]=1

        local result_file
        result_file=$(_ping_result_file "$host")

        # Use cached result if still fresh
        if [[ -f "$result_file" ]]; then
            local cached_status="" cached_time
            IFS= read -r cached_status <"$result_file" 2>/dev/null || cached_status=""
            cached_time=$(stat -c %Y "$result_file" 2>/dev/null || stat -f %m "$result_file" 2>/dev/null || echo 0)
            if [[ -n "$cached_status" ]] && (( now - cached_time <= _SSHM_PING_TTL )); then
                _SSHM_PING_STATUS["$host"]="$cached_status"
                _SSHM_PING_TIME["$host"]="$cached_time"
                continue
            fi
        fi

        # Ping already running? Keep "checking" status
        if [[ -n "${_SSHM_PING_PID[$host]:-}" ]] && kill -0 "${_SSHM_PING_PID[$host]}" 2>/dev/null; then
            _SSHM_PING_STATUS["$host"]="checking"
            continue
        fi

        # Cap concurrent background jobs to avoid fork storms on large inventories
        if (( active_jobs >= _SSHM_PING_MAX_JOBS )); then
            _SSHM_PING_STATUS["$host"]="${_SSHM_PING_STATUS[$host]:-checking}"
            continue
        fi

        # Start new background ping
        _ping_bg_check "$host"
        ((++active_jobs))
    done
}

# Poll for completed background ping checks and reap finished PIDs.
# Sets _SSHM_PING_CHANGED=1 when any host transitions state.
_poll_ping_results() {
    _SSHM_PING_CHANGED=0
    local host pid result_file status
    for host in "${!_SSHM_PING_PID[@]}"; do
        pid="${_SSHM_PING_PID[$host]}"
        [[ -z "$pid" ]] && continue
        result_file=$(_ping_result_file "$host")
        if [[ -f "$result_file" ]] || ! kill -0 "$pid" 2>/dev/null; then
            wait "$pid" 2>/dev/null || true
            if [[ -f "$result_file" ]]; then
                IFS= read -r status <"$result_file" 2>/dev/null || status="down"
            else
                status="down"
            fi
            if [[ "${_SSHM_PING_STATUS[$host]:-}" != "$status" ]]; then
                _SSHM_PING_CHANGED=1
            fi
            _SSHM_PING_STATUS["$host"]="$status"
            _SSHM_PING_TIME["$host"]=$(date +%s)
            if [[ "${_SSHM_SORT_MODE:-group}" == "status" ]]; then
                _SSHM_SORT_DIRTY=1
            fi
            _SSHM_PING_PID["$host"]=""
        fi
    done
}

# Cleanup background ping jobs and temp dir
_cleanup_ping_jobs() {
    for pid in "${_SSHM_PING_PID[@]}"; do
        [[ -n "$pid" ]] && kill "$pid" 2>/dev/null
    done
    [[ -d "$_SSHM_PING_DIR" ]] && rm -rf "$_SSHM_PING_DIR" 2>/dev/null
}

_apply_theme() {
    local name="$1"
    IFS=' ' read -r r g y b m c w bold _ <<<"${_SSHM_THEMES[$name]}"
    RED=$(_fg "$r")
    GREEN=$(_fg "$g")
    YELLOW=$(_fg "$y")
    BLUE=$(_fg "$b")
    MAGENTA=$(_fg "$m")
    CYAN=$(_fg "$c")
    WHITE=$(_fg "$w")
    BOLD=$(_bold_fg "$bold")
}

_theme_color_bar() {
    local name="$1"
    IFS=' ' read -r r g y b m c w bold _ <<<"${_SSHM_THEMES[$name]}"
    printf "%s██%s██%s██%s██%s██%s██%s██${RESET}" \
        "$(_fg "$r")" "$(_fg "$g")" "$(_fg "$y")" "$(_fg "$b")" \
        "$(_fg "$m")" "$(_fg "$c")" "$(_fg "$w")"
}

_theme_preview() {
    local name="$1"
    IFS=' ' read -r r g y b m c w bold _ <<<"${_SSHM_THEMES[$name]}"
    local red green yellow blue cyan white bold_c
    local dim=$'\033[2m'
    red=$(_fg "$r")
    green=$(_fg "$g")
    yellow=$(_fg "$y")
    blue=$(_fg "$b")
    cyan=$(_fg "$c")
    white=$(_fg "$w")
    bold_c=$(_fg "$bold")

    echo ""
    printf "  ${BOLD}${_}${RESET} 主题预览\n"
    printf "  ${DIM}────────────────────────────────────────────────────${RESET}\n"
    echo ""
    printf "  ${dim}1${RESET}  ${green}▸${RESET}  ${bold_c}web01${RESET}    ${white}22${RESET}    ${green}已连接${RESET}\n"
    printf "  ${dim}2${RESET}     ${bold_c}db01${RESET}     ${white}3306${RESET}  ${yellow}等待中${RESET}\n"
    printf "  ${dim}3${RESET}     ${bold_c}api01${RESET}    ${white}443${RESET}   ${red}离线${RESET}\n"
    echo ""
    printf "  ${cyan}主机: ${white}web01${RESET}    ${cyan}端口: ${white}22${RESET}    ${cyan}用户: ${white}root${RESET}\n"
    echo ""
    printf "  ${blue}[连接]${RESET}  ${green}[编辑]${RESET}  ${red}[删除]${RESET}\n"
}

_sshm_theme_file() {
    local conf_dir
    conf_dir=$(dirname "$_SSHM_CONF")
    echo "${conf_dir}/.theme"
}

_sshm_load_theme() {
    local theme_file
    theme_file=$(_sshm_theme_file)
    if [[ -f "$theme_file" ]]; then
        local saved_theme
        saved_theme=$(cat "$theme_file" 2>/dev/null | tr -d '[:space:]')
        if [[ -n "$saved_theme" && -n "${_SSHM_THEMES[$saved_theme]+x}" ]]; then
            _SSHM_THEME_IDX=0
            for i in "${!_SSHM_THEME_NAMES[@]}"; do
                [[ "${_SSHM_THEME_NAMES[$i]}" == "$saved_theme" ]] && _SSHM_THEME_IDX=$i && break
            done
            _apply_theme "$saved_theme"
        fi
    fi
}

_sshm_save_theme() {
    local theme_file
    theme_file=$(_sshm_theme_file)
    local current_name="${_SSHM_THEME_NAMES[$_SSHM_THEME_IDX]}"
    echo "$current_name" > "$theme_file" 2>/dev/null || true
}

_choose_theme() {
    local sel=0
    local current="${_SSHM_THEME_IDX}"
    local orig_r="$RED" orig_g="$GREEN" orig_y="$YELLOW" orig_b="$BLUE" orig_m="$MAGENTA" orig_c="$CYAN" orig_w="$WHITE" orig_bold="$BOLD"
    _apply_theme "${_SSHM_THEME_NAMES[$sel]}"

    local max_visible=12
    local total=${#_SSHM_THEME_NAMES[@]}
    local sep=""
    for ((j=0; j<54; j++)); do sep+="─"; done

    while true; do
        printf '\033[H\033[J'
        echo ""

        # Header
        _echo "  ${BOLD}${CYAN}════════════════════════════════════════════════════${RESET}"
        _echo "  ${BOLD}${YELLOW}主题选择${RESET}  ${DIM}↑↓ 切换  Enter 确认  q 取消${RESET}"
        _echo "  ${BOLD}${CYAN}════════════════════════════════════════════════════${RESET}"
        echo ""

        # Theme list with scroll
        local start=$((sel - max_visible / 2))
        ((start < 0)) && start=0
        ((start > total - max_visible)) && start=$((total - max_visible))
        ((start < 0)) && start=0

        for ((i=0; i<max_visible && i<total; i++)); do
            local idx=$((start + i))
            local tname="${_SSHM_THEME_NAMES[$idx]}"
            local label="${_SSHM_THEMES[$tname]##* }"
            local bar
            bar=$(_theme_color_bar "$tname")

            local cur_mark=" "
            local sel_mark=" "
            [[ $idx -eq $current ]] && cur_mark="${GREEN}●${RESET}"
            [[ $idx -eq $sel ]] && sel_mark="${BLUE}▶${RESET}"

            if [[ $idx -eq $sel ]]; then
                printf "  %b%b ${BOLD}%s${RESET}  %b\n" "$cur_mark" "$sel_mark" "$label" "$bar"
            else
                printf "  %b%b %-12b %b\n" "$cur_mark" "$sel_mark" "$label" "$bar"
            fi
        done

        # Scroll indicators
        if [[ $start -gt 0 ]]; then
            _echo "  ${DIM}${CYAN}▲ 还有 ${start} 项${RESET}"
        fi
        if [[ $((start + max_visible)) -lt $total ]]; then
            _echo "  ${DIM}${CYAN}▼ 还有 $((total - start - max_visible)) 项${RESET}"
        fi

        echo ""
        _echo "  ${DIM}${sep}${RESET}"

        # Preview section
        _theme_preview "${_SSHM_THEME_NAMES[$sel]}"

        echo ""
        _echo "  ${DIM}${sep}${RESET}"

        # Footer
        local current_name="${_SSHM_THEME_NAMES[$current]}"
        local current_label="${_SSHM_THEMES[$current_name]##* }"
        _echo "  ${DIM}当前: ${BOLD}${current_label}${RESET}  $(_theme_color_bar "$current_name")"

        # Handle input
        local key
        key=$(_read_key)
        case "$key" in
            UP)
                if ((sel > 0)); then
                    ((sel--))
                    _apply_theme "${_SSHM_THEME_NAMES[$sel]}"
                fi
                ;;
            DOWN)
                if ((sel < total - 1)); then
                    ((sel++))
                    _apply_theme "${_SSHM_THEME_NAMES[$sel]}"
                fi
                ;;
            ENTER)
                _SSHM_THEME_IDX=$sel
                _sshm_save_theme
                return
                ;;
            q|Q|EOF)
                RED="$orig_r"; GREEN="$orig_g"; YELLOW="$orig_y"; BLUE="$orig_b"
                MAGENTA="$orig_m"; CYAN="$orig_c"; WHITE="$orig_w"; BOLD="$orig_bold"
                _apply_theme "${_SSHM_THEME_NAMES[$current]}"
                return
                ;;
        esac
    done
}

_read_key() {
    local timeout="${1:-}"
    local key="" seq="" ch="" rc=0
    if [[ -n "$timeout" ]]; then
        IFS= read -r -s -n 1 -t "$timeout" key || rc=$?
        if (( rc != 0 )); then
            if (( rc > 128 )); then
                echo "TIMEOUT"
            else
                echo "EOF"
            fi
            return 0
        fi
    else
        IFS= read -r -s -n 1 key || rc=$?
        if (( rc != 0 )); then
            echo "EOF"
            return 0
        fi
    fi
    if [[ "$key" == $'\033' ]]; then
        if ! IFS= read -r -s -n 1 -t 0.05 ch 2>/dev/null; then
            echo "ESC"
            return 0
        fi
        seq="$ch"
        if [[ "$ch" == "[" || "$ch" == "O" ]]; then
            while IFS= read -r -s -n 1 -t 0.05 ch 2>/dev/null; do
                seq+="$ch"
                if [[ "$ch" =~ [A-Za-z~] ]]; then
                    break
                fi
            done
        fi
        case "$seq" in
            '[A'|'OA') echo "UP" ;;
            '[B'|'OB') echo "DOWN" ;;
            '[C'|'OC') echo "RIGHT" ;;
            '[D'|'OD') echo "LEFT" ;;
            '[5~')     echo "PGUP" ;;
            '[6~')     echo "PGDN" ;;
            '[H'|'[1~'|'OH') echo "HOME" ;;
            '[F'|'[4~'|'OF') echo "END" ;;
            *)         echo "ESC" ;;
        esac
    elif [[ "$key" == "" ]]; then
        echo "ENTER"
    else
        echo "$key"
    fi
}

_auth_icon() {
    [[ "$1" == "key" ]] && echo "🔑" || echo "🔒"
}

_auth_label() {
    [[ "$1" == "key" ]] && echo "密钥" || echo "密码"
}

_HAS_WC_L=0
if printf '中' | wc -L &>/dev/null; then
    _HAS_WC_L=1
fi

# Strip ANSI SGR sequences into _STRIP_OUT without spawning sed.
_strip_ansi_var() {
    local s="$1" out="" rest=""
    local esc=$'\033'
    while [[ "$s" == *"${esc}["* ]]; do
        out+="${s%%"${esc}["*}"
        rest="${s#*"${esc}["}"
        if [[ "$rest" != *m* ]]; then
            s="${esc}[${rest}"
            break
        fi
        s="${rest#*m}"
    done
    _STRIP_OUT="${out}${s}"
}

# Compute visual display width into _DW_OUT (zero-fork fast path for pure ASCII).
_display_width_var() {
    local stripped="$1"
    if [[ -z "$stripped" ]]; then
        _DW_OUT=0
        return 0
    fi
    local had_lc=0 old_lc=""
    if [[ -n "${LC_ALL+x}" ]]; then
        had_lc=1
        old_lc="$LC_ALL"
    fi
    LC_ALL=C
    local byte_len=${#stripped}
    if [[ $had_lc -eq 1 ]]; then
        LC_ALL="$old_lc"
    else
        unset LC_ALL
    fi
    local char_len=${#stripped}
    if (( byte_len == char_len )); then
        _DW_OUT=$char_len
        return 0
    fi
    if [[ $_HAS_WC_L -eq 1 ]]; then
        _DW_OUT=$(printf '%s' "$stripped" | wc -L)
    else
        _DW_OUT=$((char_len + (byte_len - char_len) / 2))
    fi
}

# Compute terminal display width (handles ANSI escapes and East Asian wide chars).
_display_width() {
    _display_width_var "$1"
    printf '%s\n' "$_DW_OUT"
}

# Truncate a plain string to fit max visual width into _TRUNC_OUT.
_truncate_plain_var() {
    local str="$1" max_w="$2"
    if (( max_w <= 0 )); then
        _TRUNC_OUT=""
        return 0
    fi
    _display_width_var "$str"
    if (( _DW_OUT <= max_w )); then
        _TRUNC_OUT="$str"
        return 0
    fi
    if (( max_w == 1 )); then
        _TRUNC_OUT="…"
        return 0
    fi
    local target=$((max_w - 1))
    local out="$str"
    while [[ -n "$out" ]]; do
        out="${out%?}"
        _display_width_var "$out"
        if (( _DW_OUT <= target )); then
            _TRUNC_OUT="${out}…"
            return 0
        fi
    done
    _TRUNC_OUT="…"
}

# Case-insensitive substring highlight into _HL_OUT preserving original casing.
_highlight_match_var() {
    local str="$1" key="$2"
    if [[ -z "$key" || "$key" == \#* ]]; then
        _HL_OUT="$str"
        return 0
    fi
    local str_lc="${str,,}"
    if [[ "$str_lc" != *"$key"* ]]; then
        _HL_OUT="$str"
        return 0
    fi
    local prefix_lc="${str_lc%%"$key"*}"
    local offset=${#prefix_lc}
    local klen=${#key}
    _HL_OUT="${str:0:offset}"$'\033[7m'"${str:offset:klen}"$'\033[0m'"${str:offset+klen}"
}

# Right-pad a string into _PAD_OUT (zero-fork for ASCII strings).
_pad_right_var() {
    local str="$1" width="$2"
    _strip_ansi_var "$str"
    _display_width_var "$_STRIP_OUT"
    local pad=$((width - _DW_OUT))
    [[ $pad -lt 0 ]] && pad=0
    printf -v _PAD_OUT '%s%*s' "$str" "$pad" ""
}

# Right-pad a string to a fixed visual width, ignoring ANSI escape codes.
_pad_right() {
    _pad_right_var "$1" "$2"
    printf '%s' "$_PAD_OUT"
}

_render_list() {
    local selected_idx="$1"
    local filter_key="${2,,}"
    local highlight="${3:-0}"
    local term_h term_w visible_h
    term_h=$(tput lines 2>/dev/null || echo 24)
    term_w=$(_term_width)
    [[ "$term_h" =~ ^[0-9]+$ ]] || term_h=24
    [[ "$term_w" =~ ^[0-9]+$ ]] || term_w=80
    visible_h=$((term_h - 4))
    (( visible_h < 3 )) && visible_h=3

    local col_group=12 col_name=14 col_hp=26
    if (( term_w < 74 )); then
        local avail=$((term_w - 18))
        (( avail < 18 )) && avail=18
        col_group=$((avail * 22 / 100))
        col_name=$((avail * 28 / 100))
        col_hp=$((avail - col_group - col_name))
        (( col_group < 5 )) && col_group=5
        (( col_name < 6 )) && col_name=6
        (( col_hp < 7 )) && col_hp=7
    fi

    local current_mtime
    current_mtime=$(stat -c %Y "$_SSHM_CONF" 2>/dev/null || stat -f %m "$_SSHM_CONF" 2>/dev/null || echo 0)
    if [[ "$current_mtime" != "${_SSHM_CONF_MTIME:-0}" || "$filter_key" != "${_SSHM_LAST_FILTER:-}" || "${_SSHM_CONF_DIRTY:-0}" -eq 1 || "${_SSHM_SORT_DIRTY:-0}" -eq 1 ]]; then
        get_all_nodes "$_SSHM_CONF" "$filter_key" ""
        _SSHM_CONF_MTIME="$current_mtime"
        _SSHM_LAST_FILTER="$filter_key"
        _SSHM_CONF_DIRTY=0
        _SSHM_SORT_DIRTY=0
        if [[ -z "$filter_key" ]]; then
            _SSHM_TOTAL_NODES=${#NODES_ARRAY[@]}
        fi
        if [[ ${#NODES_ARRAY[@]} -gt 0 ]]; then
            local sorted_output
            case "${_SSHM_SORT_MODE:-group}" in
                name)   sorted_output=$(printf "%s\n" "${NODES_ARRAY[@]}" | sort -t'|' -k2,2) ;;
                status)
                    local ranked_lines=() rhost rstat rrank
                    for node in "${NODES_ARRAY[@]}"; do
                        IFS='|' read -r _ _ _ rhost _ _ _ <<<"$node"
                        rstat="${_SSHM_PING_STATUS[$rhost]:-checking}"
                        case "$rstat" in
                            up)   rrank=0 ;;
                            down) rrank=2 ;;
                            *)    rrank=1 ;;
                        esac
                        ranked_lines+=("${rrank}|${node}")
                    done
                    sorted_output=$(printf "%s\n" "${ranked_lines[@]}" | sort -t'|' -k1,1n -k3,3 | cut -d'|' -f2-)
                    ;;
                *)      sorted_output=$(printf "%s\n" "${NODES_ARRAY[@]}" | sort -t'|' -k3,3 -k2,2) ;;
            esac
            NODES_ARRAY=()
            while IFS= read -r line; do [[ -n "$line" ]] && NODES_ARRAY+=("$line"); done <<<"$sorted_output"
        fi
    fi

    # Batch-initialize all background ping checks after node load
    _init_ping_checks

    local disp_nodes=()
    for node in "${NODES_ARRAY[@]}"; do
        IFS='|' read -r original_id name group host port type tags <<<"$node"
        disp_nodes+=("$original_id|$name|$group|$host|$port|$type|${tags:-}")
    done
    _SSHM_RENDERED_NODES=("${disp_nodes[@]}")

    local total=${#disp_nodes[@]}
    _SSHM_SCROLL_OFFSET="${_SSHM_SCROLL_OFFSET:-0}"
    if [[ $selected_idx -lt $_SSHM_SCROLL_OFFSET ]]; then _SSHM_SCROLL_OFFSET=$selected_idx; fi
    if [[ $total -gt 0 && $selected_idx -ge $((_SSHM_SCROLL_OFFSET + visible_h)) ]]; then _SSHM_SCROLL_OFFSET=$((selected_idx - visible_h + 1)); fi
    [[ $_SSHM_SCROLL_OFFSET -lt 0 ]] && _SSHM_SCROLL_OFFSET=0

    local -a _NEW_LINES=()

    local hdr="${BOLD}${CYAN}SSH Manager v${VERSION}${RESET}"
    [[ -n "$filter_key" ]] && hdr="${hdr}  ${DIM}${CYAN}过滤: ${filter_key}${RESET} ${DIM}| ${total}/${_SSHM_TOTAL_NODES:-0} 匹配 (ESC清除)${RESET}"
    local sort_l="组"; case "${_SSHM_SORT_MODE:-group}" in name) sort_l="名" ;; status) sort_l="状态" ;; esac
    _NEW_LINES+=("${BOLD}${CYAN}════════════════════════════════════════════════════════════${RESET}")
    _NEW_LINES+=(" ${hdr}")
    _NEW_LINES+=(" ${DIM}${CYAN}排序: ${sort_l} | 主题: ${_SSHM_THEME_NAMES[$((_SSHM_THEME_IDX))]}${RESET}")
    _NEW_LINES+=("${BOLD}${CYAN}════════════════════════════════════════════════════════════${RESET}")

    if [[ $total -eq 0 ]]; then
        _NEW_LINES+=("")
        _NEW_LINES+=("  ${YELLOW}${BOLD}  暂无节点${RESET}")
        _NEW_LINES+=("  ${DIM}  请按 ${RESET}${BOLD}a${RESET}${DIM} 添加新节点${RESET}")
        [[ -n "$filter_key" ]] && _NEW_LINES+=("  ${DIM}  或按 ${RESET}${BOLD}ESC${RESET}${DIM} 清除过滤条件${RESET}")
        _NEW_LINES+=("")
        _NEW_LINES+=("${BOLD}${CYAN}────────────────────────────────────────────────────────────${RESET}")
        _NEW_LINES+=(" ${DIM}sshm v${VERSION} | 按 ${BOLD}h${RESET}${DIM} 查看帮助 | ${BOLD}q${RESET}${DIM} 退出${RESET}")
    else
        local hdr_id hdr_group hdr_name hdr_hp
        _pad_right_var "#" 2; hdr_id="$_PAD_OUT"
        _pad_right_var "Group" "$col_group"; hdr_group="$_PAD_OUT"
        _pad_right_var "Name" "$col_name"; hdr_name="$_PAD_OUT"
        _pad_right_var "Host:Port" "$col_hp"; hdr_hp="$_PAD_OUT"
        _NEW_LINES+=("${DIM}   ${hdr_id}   ● ${hdr_group} ${hdr_name} ${hdr_hp}${RESET}")
        local display_id=1 idx=0 row=0
        for node in "${disp_nodes[@]}"; do
            [[ $idx -lt ${_SSHM_SCROLL_OFFSET:-0} ]] && { ((++idx)); ((++display_id)); continue; }
            [[ $row -ge $visible_h ]] && break

            IFS='|' read -r original_id name group host port type tags <<<"$node"
            local prefix=" "
            local cursor=" "
            if [[ "$highlight" -eq 1 && $idx -eq $selected_idx ]]; then
                prefix="${BOLD}${BLUE}▶${RESET}"
                cursor="${BOLD}${BLUE}▸${RESET}"
            elif [[ "$highlight" -eq 2 && $idx -eq $selected_idx ]]; then
                prefix="${BOLD}${RED}▶${RESET}"
                cursor="${BOLD}${RED}▸${RESET}"
            fi
            local auth_icon="🔒"
            [[ "$type" == "key" ]] && auth_icon="🔑"
            # Ping status indicator (pure array lookup — pings initialized in batch via _init_ping_checks)
            local ping_status ping_indicator
            ping_status="${_SSHM_PING_STATUS[$host]:-checking}"
            case "$ping_status" in
                up)   ping_indicator="${GREEN}●${RESET}" ;;
                down) ping_indicator="${RED}●${RESET}" ;;
                *)    ping_indicator="${YELLOW}◐${RESET}" ;;  # checking
            esac
            local id_str
            printf -v id_str "%2d" "$display_id"
            local group_display="${group:-Default}"
            _truncate_plain_var "$group_display" "$col_group"; group_display="$_TRUNC_OUT"
            local name_plain name_display
            _truncate_plain_var "$name" "$col_name"; name_plain="$_TRUNC_OUT"
            _highlight_match_var "$name_plain" "$filter_key"; name_display="$_HL_OUT"
            local hp_display
            _truncate_plain_var "${host}:${port}" "$col_hp"; hp_display="$_TRUNC_OUT"
            local tag_display=""
            [[ -n "${tags:-}" ]] && tag_display=" ${CYAN}#${tags//,/ #}${RESET}"
            local pad_group pad_name pad_hp
            _pad_right_var "$group_display" "$col_group"; pad_group="$_PAD_OUT"
            _pad_right_var "$name_display" "$col_name"; pad_name="$_PAD_OUT"
            _pad_right_var "$hp_display" "$col_hp"; pad_hp="$_PAD_OUT"
            _NEW_LINES+=(" ${prefix} ${YELLOW}${id_str}${RESET} ${cursor} ${DIM}●${RESET} ${pad_group} ${pad_name} ${pad_hp} ${ping_indicator} ${auth_icon}${tag_display}")
            ((++display_id)); ((++idx)); ((++row))
        done

        if [[ ${_SSHM_SCROLL_OFFSET:-0} -gt 0 ]]; then _NEW_LINES+=("  ${DIM}${CYAN}▲${RESET}"); fi
        if [[ $total -gt $((_SSHM_SCROLL_OFFSET + visible_h)) ]]; then _NEW_LINES+=("  ${DIM}${CYAN}▼ 还有 $((total - _SSHM_SCROLL_OFFSET - visible_h)) 项${RESET}"); fi

        _NEW_LINES+=("")
        local mode_hint=""
        [[ "$highlight" -eq 2 ]] && mode_hint="${BOLD}${RED}[删除模式]${RESET} "
        local sel_info=""
        if [[ $total -gt 0 && $selected_idx -lt $total ]]; then
            local sn sh
            IFS='|' read -r _ sn _ sh _ _ _ <<<"${disp_nodes[$selected_idx]}"
            sel_info="${BOLD}${BLUE}${sn}${RESET}@${GREEN}${sh}${RESET} "
        fi
        _NEW_LINES+=(" ${mode_hint}${total}个节点 ${sel_info}${DIM}| 1-9直连 Enter连接 e编辑 p预览 s排序 r历史 u撤销 d删除 x导出 i导入 t主题 h帮助 q退出${RESET}")
    fi

    if [[ -n "${_SSHM_LAST_RENDERED[*]:-}" ]]; then
        local max=${#_NEW_LINES[@]}; (( ${#_SSHM_LAST_RENDERED[@]} > max )) && max=${#_SSHM_LAST_RENDERED[@]}
        for ((i=0; i<max; i++)); do
            local new="${_NEW_LINES[i]:-}"
            local old="${_SSHM_LAST_RENDERED[i]:-}"
            if [[ "$new" != "$old" ]]; then
                printf '\033[%d;1H%s\033[K' $((i+1)) "$new"
            fi
        done
        if (( ${#_SSHM_LAST_RENDERED[@]} > ${#_NEW_LINES[@]} )); then
            for ((i=${#_NEW_LINES[@]}; i<${#_SSHM_LAST_RENDERED[@]}; i++)); do
                printf '\033[%d;1H\033[K' $((i+1))
            done
        fi
    else
        printf '\033[H\033[J'
        printf '%s\n' "${_NEW_LINES[@]}"
    fi
    _SSHM_LAST_RENDERED=("${_NEW_LINES[@]}")
}

_preview_node() {
    local target_node="$1"
    IFS='|' read -r id name group host port type tags <<<"$target_node"
    printf '\033[H\033[J'
    echo ""
    _echo "  ${BOLD}${CYAN}节点详情${RESET}"
    _echo "  ${DIM}${CYAN}────────────────────────────────────────────────────────────${RESET}"
    _echo ""
    _echo "  ${BOLD}名称:${RESET}  ${YELLOW}${name}${RESET}"
    _echo "  ${BOLD}分组:${RESET}  ${group:-Default}"
    _echo "  ${BOLD}主机:${RESET}  ${GREEN}${host}${RESET}"
    _echo "  ${BOLD}端口:${RESET}  ${GREEN}${port}${RESET}"
    local user_field
    read_node_info "$_SSHM_CONF" "$id" >/dev/null 2>&1
    user_field="${NODE_USER:-root}"
    _echo "  ${BOLD}用户:${RESET}  ${user_field}"
    _echo "  ${BOLD}认证:${RESET}  $(_auth_label "$type") $(_auth_icon "$type")"
    [[ -n "${tags:-}" ]] && _echo "  ${BOLD}标签:${RESET}  ${CYAN}#${tags//,/ #}${RESET}"
    echo ""
    local alive="无法检测"
    local ping_status
    ping_status=$(_get_ping_status "$host")
    case "$ping_status" in
        up)   alive="${GREEN}可达${RESET}" ;;
        down) alive="${RED}不可达${RESET}" ;;
        *)    alive="${YELLOW}检测中...${RESET}" ;;
    esac
    _echo "  ${BOLD}状态:${RESET}  ${alive}"
    echo ""
    _echo "  ${DIM}${BLUE}Enter${RESET} 连接   ${BLUE}e${RESET} 编辑   ${DIM}其他键返回${RESET}"
    local key
    key=$(_read_key)
    case "$key" in
        ENTER) ssh_connect "$id"; return 0 ;;
        e|E) _edit_node "$target_node"; return 0 ;;
    esac
}

_tui_connect_node() {
    local target_node="$1"
    local node_id node_name node_host
    IFS='|' read -r node_id node_name _ node_host _ _ _ <<<"$target_node"
    _record_connection "$node_name" "$node_host"
    printf '\033[H\033[J'
    _echo "\n  ${BLUE}╔══════════════════════════════════════════════════════╗${RESET}"
    _echo "  ${BLUE}║${RESET}  ${YELLOW}${BOLD}连接中:${RESET} ${node_name}"
    _echo "  ${BLUE}║${RESET}  ${GREEN}${node_host}${RESET}"
    _echo "  ${BLUE}╚══════════════════════════════════════════════════════╝${RESET}"
    echo ""
    ssh_connect "$node_id"
    local conn_status=$?
    if [[ $conn_status -ne 0 ]]; then
        case $conn_status in
            1) _echo "${RED}连接超时${RESET}" ;;
            2) _echo "${RED}认证失败${RESET}" ;;
            3) _echo "${RED}连接被拒绝${RESET}" ;;
            4) _echo "${RED}主机不可达${RESET}" ;;
            5) _echo "${RED}主机密钥验证失败${RESET}" ;;
            6) _echo "${RED}无法解析主机名${RESET}" ;;
            *) _echo "${RED}连接异常退出 ($conn_status)${RESET}" ;;
        esac
        sleep 1.5
    fi
    _SSHM_LAST_RENDERED=()
}

_interactive_list() {
    local filter_key=""
    local selected_idx=0
    local mode="normal"
    _SSHM_RENDERED_NODES=()
    _SSHM_SORT_MODE="group"
    _SSHM_SCROLL_OFFSET=0
    _SSHM_RESIZED=0

    trap 'filter_key=""; selected_idx=0; _SSHM_SCROLL_OFFSET=0' SIGINT
    trap '_SSHM_RESIZED=1' SIGWINCH
    trap '_cleanup_ping_jobs' EXIT

    local need_render=1
    while true; do
        _poll_ping_results
        if [[ $_SSHM_RESIZED -eq 1 ]]; then
            _SSHM_LAST_RENDERED=()
            _SSHM_RESIZED=0
            need_render=1
        fi
        if [[ $need_render -eq 1 || ${_SSHM_PING_CHANGED:-0} -eq 1 || ${_SSHM_SORT_DIRTY:-0} -eq 1 ]]; then
            _render_list "$selected_idx" "$filter_key" "$([[ "$mode" == "delete" ]] && echo 2 || echo 1)"
            need_render=0
        fi

        local has_pending_ping=0 p_pid
        for p_pid in "${_SSHM_PING_PID[@]}"; do
            if [[ -n "$p_pid" ]]; then
                has_pending_ping=1
                break
            fi
        done

        local key
        if [[ $has_pending_ping -eq 1 ]]; then
            key=$(_read_key 0.5)
        else
            key=$(_read_key)
        fi
        [[ "$key" == "TIMEOUT" ]] && continue
        need_render=1

        case "$key" in
        UP)
            ((selected_idx > 0)) && ((selected_idx--))
            ;;
        DOWN)
            local total=${#_SSHM_RENDERED_NODES[@]}
            ((selected_idx < total - 1)) && ((selected_idx++))
            ;;
        ENTER)
            if [[ $selected_idx -ge 0 && $selected_idx -lt ${#_SSHM_RENDERED_NODES[@]} ]]; then
                local target_node="${_SSHM_RENDERED_NODES[$selected_idx]}"
                local original_id
                IFS='|' read -r original_id _ _ _ _ _ _ <<<"$target_node"
                if [[ "$mode" == "delete" ]]; then
                    _echo "\n"
                    perform_delete "$original_id"
                    mode="normal"
                    selected_idx=0
                    _SSHM_LAST_RENDERED=()
                else
                    _tui_connect_node "$target_node"
                fi
            fi
            ;;
        ESC)
            filter_key=""
            selected_idx=0
            _SSHM_SCROLL_OFFSET=0
            ;;
        a|A)
            add_node
            _SSHM_LAST_RENDERED=()
            ;;
        d|D)
            if [[ "$mode" == "delete" ]]; then
                mode="normal"
            else
                mode="delete"
                selected_idx=0
            fi
            ;;
        s|S)
            case "$_SSHM_SORT_MODE" in
                group)  _SSHM_SORT_MODE="name" ;;
                name)   _SSHM_SORT_MODE="status" ;;
                status) _SSHM_SORT_MODE="group" ;;
            esac
            _SSHM_SORT_DIRTY=1
            selected_idx=0
            _SSHM_SCROLL_OFFSET=0
            ;;
        r|R)
            if [[ -f "$_SSHM_HISTORY_FILE" ]]; then
    printf '\033[H\033[J'
                _echo "  ${BOLD}${CYAN}最近连接${RESET}"
                _echo "  ${DIM}${CYAN}────────────────────────────────────────────────────────────${RESET}"
                echo ""
                local i=1
                while IFS='|' read -r name host ts; do
                    local dt
                    dt=$(date -d "@$ts" '+%m-%d %H:%M' 2>/dev/null || date -r "$ts" '+%m-%d %H:%M' 2>/dev/null || echo "---")
                    printf "  ${YELLOW}%2d.${RESET} %-16s %-22s %s\n" "$i" "$name" "$host" "$dt"
                    ((i++))
                done < <(_get_recent)
                echo ""
                _echo "  ${DIM}按任意键返回...${RESET}"
                read -n 1 -r -p "" _
            else
                _echo "\n${YELLOW}暂无连接历史${RESET}"
                sleep 1
            fi
            _SSHM_LAST_RENDERED=()
            ;;
        e|E)
            if [[ $selected_idx -ge 0 && $selected_idx -lt ${#_SSHM_RENDERED_NODES[@]} ]]; then
                _edit_node "${_SSHM_RENDERED_NODES[$selected_idx]}"
                _SSHM_LAST_RENDERED=()
            fi
            ;;
        x|X)
            export_config
            _SSHM_LAST_RENDERED=()
            ;;
        p|P)
            if [[ $selected_idx -ge 0 && $selected_idx -lt ${#_SSHM_RENDERED_NODES[@]} ]]; then
                _preview_node "${_SSHM_RENDERED_NODES[$selected_idx]}"
                _SSHM_LAST_RENDERED=()
            fi
            ;;
        t|T)
            _choose_theme
            _SSHM_LAST_RENDERED=()
            ;;
        i|I)
            import_config
            _SSHM_LAST_RENDERED=()
            ;;
        h|H)
            show_help
            _SSHM_LAST_RENDERED=()
            ;;
        q|Q|EOF)
            return
            ;;
        g)
            selected_idx=0
            ;;
        G)
            local total=${#_SSHM_RENDERED_NODES[@]}
            ((total > 0)) && selected_idx=$((total - 1))
            ;;
        u|U)
            _undo_delete
            _SSHM_LAST_RENDERED=()
            ;;
        1|2|3|4|5|6|7|8|9)
            if [[ -n "$filter_key" ]]; then
                filter_key="${filter_key}${key,,}"
                selected_idx=0
            else
                local num_idx=$((key - 1))
                if [[ $num_idx -lt ${#_SSHM_RENDERED_NODES[@]} ]]; then
                    _tui_connect_node "${_SSHM_RENDERED_NODES[$num_idx]}"
                fi
            fi
            ;;
        $'\177'|$'\010')
            if [[ -n "$filter_key" ]]; then
                filter_key="${filter_key%?}"
                selected_idx=0
            fi
            ;;
        [[:print:]])
            filter_key="${filter_key}${key,,}"
            selected_idx=0
            ;;
        esac
    done
}

show_help() {
    printf '\033[H\033[J'
    echo ""
    _echo "  ${BOLD}${CYAN}SSH Manager v${VERSION} 帮助${RESET}"
    _echo "  ${DIM}${CYAN}────────────────────────────────────────────────────────────${RESET}"
    echo ""
    _echo "  ${BOLD}${GREEN}列表导航${RESET}"
    _echo "    ${BLUE}↑ ↓${RESET}        选择节点，当前行高亮"
    _echo "    ${BLUE}g / G${RESET}      跳转顶部 / 底部"
    _echo "    ${BLUE}1-9${RESET}        快速直连对应序号节点"
    _echo "    ${BLUE}Enter${RESET}      连接到选中节点"
    _echo "    ${BLUE}输入文字${RESET}   实时过滤节点列表（支持 #tag 按标签过滤）"
    _echo "    ${BLUE}ESC${RESET}        清除过滤条件"
    _echo "    ${BLUE}退格${RESET}       删除最后一个过滤字符"
    echo ""
    _echo "  ${BOLD}${GREEN}快捷键${RESET}"
    _echo "    ${BLUE}a${RESET}   添加节点     ${BLUE}e${RESET}   编辑节点     ${BLUE}d${RESET}   删除模式"
    _echo "    ${BLUE}u${RESET}   撤销删除     ${BLUE}p${RESET}   预览详情     ${BLUE}s${RESET}   切换排序"
    _echo "    ${BLUE}r${RESET}   最近连接     ${BLUE}x${RESET}   导出配置     ${BLUE}i${RESET}   导入配置"
    _echo "    ${BLUE}t${RESET}   主题切换     ${BLUE}h${RESET}   帮助         ${BLUE}q${RESET}   退出"
    echo ""
    _echo "  ${BOLD}${GREEN}命令行${RESET}"
    _echo "    sshm <keyword>       直接搜索并连接匹配节点"
    _echo "    sshm --config <f>    使用指定配置文件"
    _echo "    sshm --list          列出所有节点"
    _echo "    sshm --list --format json   JSON 格式输出"
    _echo "    sshm --validate      校验配置文件"
    _echo "    sshm --help          显示帮助"
    echo ""
    _echo "  ${BOLD}${GREEN}环境变量${RESET}"
    echo "    ${BLUE}SSH_MANAGER_CONFIG${RESET}   配置文件路径"
    echo ""
    _echo "  ${YELLOW}${BOLD}安全提示${RESET}"
    _echo "    ${DIM}密码以明文存储在 config.yaml 中，请确保文件权限为 600，${RESET}"
    _echo "    ${DIM}并推荐使用 SSH 密钥认证。${RESET}"
    echo ""
    _echo "  ${DIM}按任意键返回...${RESET}"
    read -n 1 -r -p "" _
    echo
}
