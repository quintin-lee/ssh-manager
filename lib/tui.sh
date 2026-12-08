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

_bg() {
    local c=$1
    if (( (c >= 40 && c <= 47) || (c >= 100 && c <= 107) )); then
        printf '\033[%sm' "$c"
    else
        printf '\033[48;5;%sm' "$c"
    fi
}

SEL_BG=$'\033[48;5;236m'
DEL_BG=$'\033[48;5;52m'
ACCENT=$'\033[36m'

_TUI_IN_ALT=0
_tui_enter_alt_screen() {
    if [[ -t 1 && $_TUI_IN_ALT -eq 0 ]]; then
        printf '\033[?1049h\033[?25l'
        _TUI_IN_ALT=1
    fi
}

_tui_leave_alt_screen() {
    if [[ -t 1 && $_TUI_IN_ALT -eq 1 ]]; then
        printf '\033[?25h\033[?1049l'
        _TUI_IN_ALT=0
    fi
}

_tui_cursor_show() {
    [[ -t 1 ]] && printf '\033[?25h'
}

_tui_cursor_hide() {
    [[ -t 1 ]] && printf '\033[?25l'
}

declare -gA _SSHM_THEMES
# Format: name="fg_red fg_green fg_yellow fg_blue fg_magenta fg_cyan fg_white bold_color sel_bg accent label"
_SSHM_THEMES[dark]="196 40 220 39 141 44 252 255 236 39 深色"
_SSHM_THEMES[light]="160 28 136 26 127 30 235 232 254 26 亮色"
_SSHM_THEMES[ocean]="203 43 221 39 111 45 253 255 24 39 海洋"
_SSHM_THEMES[sunset]="196 179 214 208 175 222 254 255 52 208 日落"
_SSHM_THEMES[forest]="167 71 179 36 108 79 253 255 22 71 森林"
_SSHM_THEMES[monokai]="197 148 221 81 141 81 255 231 237 148 Monokai"
_SSHM_THEMES[nord]="203 108 222 110 139 116 253 255 238 110 Nord"
_SSHM_THEMES[dracula]="203 84 228 141 212 117 255 231 238 141 Dracula"
_SSHM_THEMES[gruvbox]="167 142 214 109 175 108 223 229 237 214 Gruvbox"
_SSHM_THEMES[tokyo-night]="203 114 221 111 176 80 253 255 237 111 TokyoNight"
_SSHM_THEMES[catppuccin]="211 150 223 117 183 116 254 255 238 183 Catppuccin"
_SSHM_THEMES[ayu]="203 150 221 75 177 80 253 255 237 221 Ayu"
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

# Cleanup background ping jobs, temp dir, and terminal screen state
_cleanup_ping_jobs() {
    local pid
    for pid in "${_SSHM_PING_PID[@]}"; do
        if [[ -n "$pid" ]]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    [[ -d "${_SSHM_PING_DIR:-}" ]] && rm -rf "$_SSHM_PING_DIR" 2>/dev/null || true
    _tui_leave_alt_screen
}

_apply_theme() {
    local name="$1"
    local r g y b m c w bold sel_bg accent
    IFS=' ' read -r r g y b m c w bold sel_bg accent _ <<<"${_SSHM_THEMES[$name]}"
    RED=$(_fg "$r")
    GREEN=$(_fg "$g")
    YELLOW=$(_fg "$y")
    BLUE=$(_fg "$b")
    MAGENTA=$(_fg "$m")
    CYAN=$(_fg "$c")
    WHITE=$(_fg "$w")
    BOLD=$(_bold_fg "$bold")
    SEL_BG=$(_bg "${sel_bg:-236}")
    ACCENT=$(_fg "${accent:-$c}")
}

_theme_color_bar() {
    local name="$1"
    local r g y b m c w bold sel_bg accent
    IFS=' ' read -r r g y b m c w bold sel_bg accent _ <<<"${_SSHM_THEMES[$name]}"
    printf "%s██%s██%s██%s██%s██%s██%s██${RESET}" \
        "$(_fg "$r")" "$(_fg "$g")" "$(_fg "$y")" "$(_fg "$b")" \
        "$(_fg "$m")" "$(_fg "$c")" "$(_fg "$w")"
}

_theme_preview() {
    local name="$1"
    local r g y b m c w bold sel_bg accent label
    IFS=' ' read -r r g y b m c w bold sel_bg accent label <<<"${_SSHM_THEMES[$name]}"
    local red green yellow blue cyan white bold_c s_bg acc
    local dim=$'\033[2m'
    red=$(_fg "$r")
    green=$(_fg "$g")
    yellow=$(_fg "$y")
    blue=$(_fg "$b")
    cyan=$(_fg "$c")
    white=$(_fg "$w")
    bold_c=$(_fg "$bold")
    s_bg=$(_bg "${sel_bg:-236}")
    acc=$(_fg "${accent:-$c}")

    echo ""
    printf "  ${acc}╭─ ${BOLD}${label}${RESET}${acc} 主题预览 ──────────────────────────────────╮${RESET}\n"
    printf "  ${acc}│${RESET} ${s_bg}${acc}▸${RESET}${s_bg} ${yellow} 1${RESET}${s_bg}  ${bold_c}web01${RESET}${s_bg}   ${white}10.0.0.1${dim}:22${RESET}${s_bg}    ${green}●${RESET}${s_bg} ${yellow}[KEY]${RESET}${s_bg}       ${RESET}${acc}│${RESET}\n"
    printf "  ${acc}│${RESET}   ${yellow} 2${RESET}  ${bold_c}db01${RESET}    ${white}10.0.0.2${dim}:3306${RESET}  ${yellow}◐${RESET} ${blue}[PWD]${RESET}       ${acc}│${RESET}\n"
    printf "  ${acc}│${RESET}   ${yellow} 3${RESET}  ${bold_c}api01${RESET}   ${white}10.0.0.3${dim}:443${RESET}   ${red}●${RESET} ${yellow}[KEY]${RESET}       ${acc}│${RESET}\n"
    printf "  ${acc}│${RESET} ${cyan}主机:${RESET} ${white}web01${RESET}   ${cyan}用户:${RESET} ${white}root${RESET}   ${blue}[连接]${RESET} ${green}[编辑]${RESET} ${red}[删除]${RESET} ${acc}│${RESET}\n"
    printf "  ${acc}╰──────────────────────────────────────────────────╯${RESET}\n"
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
    local sel=$_SSHM_THEME_IDX
    local current="${_SSHM_THEME_IDX}"
    local orig_r="$RED" orig_g="$GREEN" orig_y="$YELLOW" orig_b="$BLUE" orig_m="$MAGENTA" orig_c="$CYAN" orig_w="$WHITE" orig_bold="$BOLD"
    _apply_theme "${_SSHM_THEME_NAMES[$sel]}"

    local max_visible=8
    local total=${#_SSHM_THEME_NAMES[@]}

    while true; do
        printf '\033[H\033[J'
        echo ""

        # Header
        _echo "  ${ACCENT}╭──────────────────────────────────────────────────╮${RESET}"
        _echo "  ${ACCENT}│${RESET} ${BOLD}${YELLOW}主题选择${RESET}  ${DIM}↑↓ 切换  Enter 应用  q 取消${RESET}          ${ACCENT}│${RESET}"
        _echo "  ${ACCENT}╰──────────────────────────────────────────────────╯${RESET}"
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
            [[ $idx -eq $sel ]] && sel_mark="${ACCENT}▸${RESET}"

            local lbl_pad
            _pad_right_var "$label" 12; lbl_pad="$_PAD_OUT"
            if [[ $idx -eq $sel ]]; then
                printf "  ${SEL_BG}%b%b ${BOLD}%s${RESET}${SEL_BG}  %b  ${RESET}\n" "$cur_mark" "$sel_mark" "$lbl_pad" "$bar"
            else
                printf "  %b%b %s  %b\n" "$cur_mark" "$sel_mark" "$lbl_pad" "$bar"
            fi
        done

        # Scroll indicators
        if [[ $start -gt 0 ]]; then
            _echo "  ${DIM}${CYAN}▲ 还有 ${start} 项${RESET}"
        fi
        if [[ $((start + max_visible)) -lt $total ]]; then
            _echo "  ${DIM}${CYAN}▼ 还有 $((total - start - max_visible)) 项${RESET}"
        fi

        # Preview section
        _theme_preview "${_SSHM_THEME_NAMES[$sel]}"

        # Footer
        local current_name="${_SSHM_THEME_NAMES[$current]}"
        local current_label="${_SSHM_THEMES[$current_name]##* }"
        echo ""
        _echo "  ${DIM}当前生效: ${BOLD}${current_label}${RESET}  $(_theme_color_bar "$current_name")"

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
    [[ "$1" == "key" ]] && echo "${YELLOW}[KEY]${RESET}" || echo "${BLUE}[PWD]${RESET}"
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

# Repeat a single character N times into _REP_OUT (zero-fork).
_repeat_char_var() {
    local ch="$1" count="$2"
    if (( count <= 0 )); then
        _REP_OUT=""
        return 0
    fi
    local spaces
    printf -v spaces '%*s' "$count" ""
    _REP_OUT="${spaces// /$ch}"
}

# Format a line inside a box border with exact inner width and right border char.
_box_line_var() {
    local content="$1" inner_w="$2" right_ch="${3:-${ACCENT}│${RESET}}" row_bg="${4:-}"
    _strip_ansi_var "$content"
    _display_width_var "$_STRIP_OUT"
    local pad=$((inner_w - _DW_OUT))
    if (( pad < 0 )); then
        # Trim plain overflow while keeping trailing reset intact
        _truncate_plain_var "$_STRIP_OUT" "$inner_w"
        content="$_TRUNC_OUT"
        _display_width_var "$content"
        pad=$((inner_w - _DW_OUT))
        (( pad < 0 )) && pad=0
    fi
    local sp=""
    (( pad > 0 )) && printf -v sp '%*s' "$pad" ""
    if [[ -n "$row_bg" ]]; then
        local bg_content="${content//${RESET}/${RESET}${row_bg}}"
        _BOX_OUT="${ACCENT}│${RESET}${row_bg}${bg_content}${sp}${RESET}${right_ch}"
    else
        _BOX_OUT="${ACCENT}│${RESET}${content}${sp}${right_ch}"
    fi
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
    local box_w=$term_w
    (( box_w < 60 )) && box_w=60
    (( box_w > 120 )) && box_w=120
    local inner_w=$((box_w - 2))
    visible_h=$((term_h - 8))
    (( visible_h < 3 )) && visible_h=3

    local col_group=11 col_name=14 col_hp=25
    if (( inner_w < 74 )); then
        local avail=$((inner_w - 22))
        (( avail < 18 )) && avail=18
        col_group=$((avail * 22 / 100))
        col_name=$((avail * 28 / 100))
        col_hp=$((avail - col_group - col_name))
        (( col_group < 5 )) && col_group=5
        (( col_name < 6 )) && col_name=6
        (( col_hp < 7 )) && col_hp=7
    elif (( inner_w > 84 )); then
        local extra=$((inner_w - 84))
        local add_name=$((extra / 3))
        local add_hp=$((extra / 3))
        (( add_name > 8 )) && add_name=8
        (( add_hp > 10 )) && add_hp=10
        (( col_name += add_name ))
        (( col_hp += add_hp ))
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

    local disp_nodes=() up_count=0
    for node in "${NODES_ARRAY[@]}"; do
        IFS='|' read -r original_id name group host port type tags <<<"$node"
        disp_nodes+=("$original_id|$name|$group|$host|$port|$type|${tags:-}")
        [[ "${_SSHM_PING_STATUS[$host]:-}" == "up" ]] && ((++up_count))
    done
    _SSHM_RENDERED_NODES=("${disp_nodes[@]}")

    local total=${#disp_nodes[@]}
    _SSHM_SCROLL_OFFSET="${_SSHM_SCROLL_OFFSET:-0}"
    if [[ $selected_idx -lt $_SSHM_SCROLL_OFFSET ]]; then _SSHM_SCROLL_OFFSET=$selected_idx; fi
    if [[ $total -gt 0 && $selected_idx -ge $((_SSHM_SCROLL_OFFSET + visible_h)) ]]; then _SSHM_SCROLL_OFFSET=$((selected_idx - visible_h + 1)); fi
    [[ $_SSHM_SCROLL_OFFSET -lt 0 ]] && _SSHM_SCROLL_OFFSET=0

    local hbar
    _repeat_char_var "─" "$inner_w"
    hbar="$_REP_OUT"

    local -a _NEW_LINES=()

    # Header card
    local sort_l="组"; case "${_SSHM_SORT_MODE:-group}" in name) sort_l="名" ;; status) sort_l="状态" ;; esac
    local tname="${_SSHM_THEME_NAMES[$((_SSHM_THEME_IDX))]}"
    local tlabel="${_SSHM_THEMES[$tname]##* }"
    local title_left=" ${BOLD}${ACCENT}SSH Manager${RESET} ${DIM}v${VERSION}${RESET}"
    local title_right="${GREEN}●${RESET} ${up_count}/${total} 在线 ${DIM}·${RESET} 排序:${CYAN}${sort_l}${RESET} ${DIM}·${RESET} 主题:${MAGENTA}${tlabel}${RESET} "
    _strip_ansi_var "$title_left"; _display_width_var "$_STRIP_OUT"; local lw=$_DW_OUT
    _strip_ansi_var "$title_right"; _display_width_var "$_STRIP_OUT"; local rw=$_DW_OUT
    local mid_gap=$((inner_w - lw - rw))
    local gap_sp=""
    (( mid_gap > 1 )) && printf -v gap_sp '%*s' "$mid_gap" "" || gap_sp="  "
    _NEW_LINES+=("${ACCENT}╭${hbar}╮${RESET}")
    _box_line_var "${title_left}${gap_sp}${title_right}" "$inner_w"
    _NEW_LINES+=("$_BOX_OUT")

    local search_line=""
    if [[ -n "$filter_key" ]]; then
        search_line=" ${ACCENT}/${RESET} ${BOLD}${filter_key}${RESET}${DIM}_${RESET}  ${DIM}(${total}/${_SSHM_TOTAL_NODES:-0} 匹配 · ESC 清除)${RESET}"
    else
        search_line=" ${ACCENT}/${RESET} ${DIM}输入关键词或 #tag 实时过滤...${RESET}"
    fi
    _box_line_var "$search_line" "$inner_w"
    _NEW_LINES+=("$_BOX_OUT")
    _NEW_LINES+=("${ACCENT}├${hbar}┤${RESET}")

    if [[ $total -eq 0 ]]; then
        _box_line_var "" "$inner_w"; _NEW_LINES+=("$_BOX_OUT")
        _box_line_var "  ${YELLOW}${BOLD}暂无节点${RESET}" "$inner_w"; _NEW_LINES+=("$_BOX_OUT")
        _box_line_var "  ${DIM}请按 ${RESET}${BOLD}a${RESET}${DIM} 添加新节点，或按 ${RESET}${BOLD}i${RESET}${DIM} 导入配置${RESET}" "$inner_w"; _NEW_LINES+=("$_BOX_OUT")
        [[ -n "$filter_key" ]] && { _box_line_var "  ${DIM}按 ${RESET}${BOLD}ESC${RESET}${DIM} 清除当前过滤条件${RESET}" "$inner_w"; _NEW_LINES+=("$_BOX_OUT"); }
        _box_line_var "" "$inner_w"; _NEW_LINES+=("$_BOX_OUT")
        _NEW_LINES+=("${ACCENT}├${hbar}┤${RESET}")
        _box_line_var " ${DIM}${BOLD}a${RESET}${DIM} 添加  ${BOLD}i${RESET}${DIM} 导入  ${BOLD}t${RESET}${DIM} 主题  ${BOLD}h${RESET}${DIM} 帮助  ${BOLD}q${RESET}${DIM} 退出${RESET}" "$inner_w"
        _NEW_LINES+=("$_BOX_OUT")
        _NEW_LINES+=("${ACCENT}╰${hbar}╯${RESET}")
    else
        local hdr_id hdr_group hdr_name hdr_hp
        _pad_right_var "#" 2; hdr_id="$_PAD_OUT"
        _pad_right_var "Group" "$col_group"; hdr_group="$_PAD_OUT"
        _pad_right_var "Name" "$col_name"; hdr_name="$_PAD_OUT"
        _pad_right_var "Host:Port" "$col_hp"; hdr_hp="$_PAD_OUT"
        _box_line_var "${DIM}   ${hdr_id} ${hdr_group} ${hdr_name} ${hdr_hp} 状态 认证  标签${RESET}" "$inner_w"
        _NEW_LINES+=("$_BOX_OUT")

        local scrollable=0 sb_start=0 sb_end=0
        if (( total > visible_h )); then
            scrollable=1
            local sb_size=$(( (visible_h * visible_h + total - 1) / total ))
            (( sb_size < 1 )) && sb_size=1
            (( sb_size > visible_h )) && sb_size=$visible_h
            sb_start=$(( _SSHM_SCROLL_OFFSET * (visible_h - sb_size) / (total - visible_h) ))
            sb_end=$((sb_start + sb_size))
        fi

        local display_id=1 idx=0 row=0 prev_group=""
        for node in "${disp_nodes[@]}"; do
            [[ $idx -lt $_SSHM_SCROLL_OFFSET ]] && { ((++idx)); ((++display_id)); continue; }
            [[ $row -ge $visible_h ]] && break

            IFS='|' read -r original_id name group host port type tags <<<"$node"
            local prefix=" " row_bg=""
            if [[ "$highlight" -eq 1 && $idx -eq $selected_idx ]]; then
                prefix="${BOLD}${ACCENT}▸${RESET}"
                row_bg="$SEL_BG"
            elif [[ "$highlight" -eq 2 && $idx -eq $selected_idx ]]; then
                prefix="${BOLD}${RED}✕${RESET}"
                row_bg="$DEL_BG"
            fi

            local auth_badge="${BLUE}[PWD]${RESET}"
            [[ "$type" == "key" ]] && auth_badge="${YELLOW}[KEY]${RESET}"

            local ping_status ping_indicator
            ping_status="${_SSHM_PING_STATUS[$host]:-checking}"
            case "$ping_status" in
                up)   ping_indicator="${GREEN}●${RESET}" ;;
                down) ping_indicator="${RED}○${RESET}" ;;
                *)    ping_indicator="${YELLOW}◐${RESET}" ;;
            esac

            local id_str
            printf -v id_str "%2d" "$display_id"

            local raw_group="${group:-Default}"
            local group_display="$raw_group"
            if [[ "${_SSHM_SORT_MODE:-group}" == "group" && $row -gt 0 && "$raw_group" == "$prev_group" ]]; then
                group_display="${DIM}  ·${RESET}"
            else
                _truncate_plain_var "$raw_group" "$col_group"
                group_display="${CYAN}${_TRUNC_OUT}${RESET}"
            fi
            prev_group="$raw_group"

            local name_plain name_display
            _truncate_plain_var "$name" "$col_name"; name_plain="$_TRUNC_OUT"
            _highlight_match_var "$name_plain" "$filter_key"; name_display="$_HL_OUT"
            [[ $idx -eq $selected_idx ]] && name_display="${BOLD}${name_display}${RESET}"

            local hp_plain="${host}:${port}" hp_display
            _truncate_plain_var "$hp_plain" "$col_hp"; hp_plain="$_TRUNC_OUT"
            if [[ "$hp_plain" == *":${port}" ]]; then
                local h_only="${hp_plain%":${port}"}"
                hp_display="${h_only}${DIM}:${port}${RESET}"
            else
                hp_display="$hp_plain"
            fi

            local pad_group pad_name pad_hp
            _pad_right_var "$group_display" "$col_group"; pad_group="$_PAD_OUT"
            _pad_right_var "$name_display" "$col_name"; pad_name="$_PAD_OUT"
            _pad_right_var "$hp_display" "$col_hp"; pad_hp="$_PAD_OUT"

            local row_prefix=" ${prefix}${YELLOW}${id_str}${RESET} ${pad_group} ${pad_name} ${pad_hp}  ${ping_indicator}   ${auth_badge}"
            local tag_display=""
            if [[ -n "${tags:-}" ]]; then
                _strip_ansi_var "$row_prefix"; _display_width_var "$_STRIP_OUT"
                local rem_tag_w=$((inner_w - _DW_OUT - 2))
                if (( rem_tag_w >= 4 )); then
                    local raw_tags="#${tags//,/ #}"
                    _truncate_plain_var "$raw_tags" "$rem_tag_w"
                    tag_display=" ${MAGENTA}${_TRUNC_OUT}${RESET}"
                fi
            fi

            local right_ch="${ACCENT}│${RESET}"
            if [[ $scrollable -eq 1 ]]; then
                if (( row >= sb_start && row < sb_end )); then
                    right_ch="${ACCENT}█${RESET}"
                else
                    right_ch="${DIM}│${RESET}"
                fi
            fi

            _box_line_var "${row_prefix}${tag_display}" "$inner_w" "$right_ch" "$row_bg"
            _NEW_LINES+=("$_BOX_OUT")
            ((++display_id)); ((++idx)); ((++row))
        done

        # Footer divider + status bar
        _NEW_LINES+=("${ACCENT}├${hbar}┤${RESET}")
        local mode_hint=""
        [[ "$highlight" -eq 2 ]] && mode_hint="${BOLD}${RED}[删除模式: Enter确认 / d取消]${RESET} "
        local sel_info=""
        if [[ $total -gt 0 && $selected_idx -lt $total ]]; then
            local sn sh
            IFS='|' read -r _ sn _ sh _ _ _ <<<"${disp_nodes[$selected_idx]}"
            sel_info="${BOLD}${ACCENT}${sn}${RESET}${DIM}@${RESET}${GREEN}${sh}${RESET}"
        fi
        local hints
        if (( inner_w >= 96 )); then
            hints="${DIM}1-9直连 Enter连接 a增 e编 d删 u撤 p览 s排 r史 t主题 x导 i入 h助 q退${RESET}"
        else
            hints="${DIM}Enter连 1-9 a增 e编 d删 u撤 p览 s排 r史 t主题 h助 q退${RESET}"
        fi
        local footer_content=" ${mode_hint}${sel_info}"
        _strip_ansi_var "$footer_content"; _display_width_var "$_STRIP_OUT"; local fw=$_DW_OUT
        _strip_ansi_var "$hints"; _display_width_var "$_STRIP_OUT"; local hw=$_DW_OUT
        if (( fw + hw + 2 <= inner_w )); then
            local fgap=$((inner_w - fw - hw - 1))
            local fgsp=""
            (( fgap > 0 )) && printf -v fgsp '%*s' "$fgap" ""
            footer_content="${footer_content}${fgsp}${hints} "
        elif (( fw + 2 <= inner_w )); then
            footer_content=" ${mode_hint}${sel_info} ${DIM}| h帮助 q退出${RESET}"
        fi
        _box_line_var "$footer_content" "$inner_w"
        _NEW_LINES+=("$_BOX_OUT")
        _NEW_LINES+=("${ACCENT}╰${hbar}╯${RESET}")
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
    _echo "  ${ACCENT}╭─ ${BOLD}节点详情${RESET}${ACCENT} ───────────────────────────────────────────╮${RESET}"
    _echo "  ${ACCENT}│${RESET}  ${BOLD}名称:${RESET}  ${YELLOW}${name}${RESET}"
    _echo "  ${ACCENT}│${RESET}  ${BOLD}分组:${RESET}  ${CYAN}${group:-Default}${RESET}"
    _echo "  ${ACCENT}│${RESET}  ${BOLD}主机:${RESET}  ${GREEN}${host}${RESET}"
    _echo "  ${ACCENT}│${RESET}  ${BOLD}端口:${RESET}  ${WHITE}${port}${RESET}"
    local user_field
    read_node_info "$_SSHM_CONF" "$id" >/dev/null 2>&1
    user_field="${NODE_USER:-root}"
    _echo "  ${ACCENT}│${RESET}  ${BOLD}用户:${RESET}  ${user_field}"
    _echo "  ${ACCENT}│${RESET}  ${BOLD}认证:${RESET}  $(_auth_label "$type") $(_auth_icon "$type")"
    [[ -n "${tags:-}" ]] && _echo "  ${ACCENT}│${RESET}  ${BOLD}标签:${RESET}  ${MAGENTA}#${tags//,/ #}${RESET}"
    local alive="无法检测"
    local ping_status
    ping_status=$(_get_ping_status "$host")
    case "$ping_status" in
        up)   alive="${GREEN}● 可达${RESET}" ;;
        down) alive="${RED}○ 不可达${RESET}" ;;
        *)    alive="${YELLOW}◐ 检测中...${RESET}" ;;
    esac
    _echo "  ${ACCENT}│${RESET}  ${BOLD}状态:${RESET}  ${alive}"
    _echo "  ${ACCENT}╰──────────────────────────────────────────────────────╯${RESET}"
    echo ""
    _echo "  ${GREEN}Enter${RESET} 连接   ${BLUE}e${RESET} 编辑   ${DIM}其他键返回${RESET}"
    local key
    key=$(_read_key)
    case "$key" in
        ENTER) _tui_connect_node "$target_node"; return 0 ;;
        e|E) _edit_node "$target_node"; return 0 ;;
    esac
}

_tui_connect_node() {
    local target_node="$1"
    local node_id node_name node_host
    IFS='|' read -r node_id node_name _ node_host _ _ _ <<<"$target_node"
    _record_connection "$node_name" "$node_host"
    _tui_leave_alt_screen
    _tui_cursor_show
    printf '\033[H\033[J'
    _echo "\n  ${ACCENT}╭──────────────────────────────────────────────────────╮${RESET}"
    _echo "  ${ACCENT}│${RESET}  ${YELLOW}${BOLD}连接中:${RESET} ${node_name}"
    _echo "  ${ACCENT}│${RESET}  ${GREEN}${node_host}${RESET}"
    _echo "  ${ACCENT}╰──────────────────────────────────────────────────────╯${RESET}"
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
    _tui_enter_alt_screen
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
    _tui_enter_alt_screen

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
                echo ""
                _echo "  ${ACCENT}╭─ ${BOLD}最近连接${RESET}${ACCENT} ───────────────────────────────────────────╮${RESET}"
                local i=1
                while IFS='|' read -r name host ts; do
                    local dt
                    dt=$(date -d "@$ts" '+%m-%d %H:%M' 2>/dev/null || date -r "$ts" '+%m-%d %H:%M' 2>/dev/null || echo "---")
                    printf "  ${ACCENT}│${RESET} ${YELLOW}%2d.${RESET} %-16s ${GREEN}%-22s${RESET} ${DIM}%s${RESET}\n" "$i" "$name" "$host" "$dt"
                    ((++i))
                done < <(_get_recent)
                _echo "  ${ACCENT}╰──────────────────────────────────────────────────────╯${RESET}"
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
    _echo "  ${ACCENT}╭─ ${BOLD}SSH Manager v${VERSION} 帮助${RESET}${ACCENT} ────────────────────────────────────╮${RESET}"
    _echo "  ${ACCENT}│${RESET} ${BOLD}${GREEN}列表导航${RESET}"
    _echo "  ${ACCENT}│${RESET}   ${CYAN}↑ ↓ / PgUp PgDn${RESET}   选择节点            ${CYAN}g / G${RESET}     跳到顶部 / 底部"
    _echo "  ${ACCENT}│${RESET}   ${CYAN}Enter / 1-9${RESET}       连接到节点          ${CYAN}输入文字${RESET}  实时过滤 (支持 #tag)"
    _echo "  ${ACCENT}│${RESET}   ${CYAN}ESC / 退格${RESET}        清除 / 删减过滤     ${CYAN}Ctrl+C${RESET}    重置过滤并返回顶部"
    _echo "  ${ACCENT}│${RESET}"
    _echo "  ${ACCENT}│${RESET} ${BOLD}${GREEN}快捷键${RESET}"
    _echo "  ${ACCENT}│${RESET}   ${CYAN}a${RESET} 添加   ${CYAN}e${RESET} 编辑   ${CYAN}d${RESET} 删除   ${CYAN}u${RESET} 撤销   ${CYAN}p${RESET} 预览   ${CYAN}s${RESET} 排序"
    _echo "  ${ACCENT}│${RESET}   ${CYAN}r${RESET} 历史   ${CYAN}x${RESET} 导出   ${CYAN}i${RESET} 导入   ${CYAN}t${RESET} 主题   ${CYAN}h${RESET} 帮助   ${CYAN}q${RESET} 退出"
    _echo "  ${ACCENT}│${RESET}"
    _echo "  ${ACCENT}│${RESET} ${BOLD}${GREEN}命令行与环境${RESET}"
    _echo "  ${ACCENT}│${RESET}   sshm <keyword>             搜索并直连匹配节点"
    _echo "  ${ACCENT}│${RESET}   sshm --config <file>       指定配置文件 (或 SSH_MANAGER_CONFIG)"
    _echo "  ${ACCENT}│${RESET}   sshm --list --format json  以 text / json 列出节点"
    _echo "  ${ACCENT}│${RESET}   sshm --validate            校验配置文件语法"
    _echo "  ${ACCENT}╰──────────────────────────────────────────────────────────────╯${RESET}"
    echo ""
    _echo "  ${YELLOW}安全提示:${RESET} ${DIM}推荐优先使用 SSH 密钥认证或 (env:VAR) 引用密码。${RESET}"
    echo ""
    _echo "  ${DIM}按任意键返回...${RESET}"
    read -n 1 -r -p "" _
    echo
}
