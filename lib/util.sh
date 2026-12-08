#!/usr/bin/env bash
# ============================================================================
# util.sh — Terminal utilities, formatting helpers, connection history
#
# Small reusable functions used across the TUI and CLI.
#
# Key functions:
#   _term_width              — get terminal width (cols)
#   _record_connection       — log connection to history file (deduplicated)
#   _get_recent              — read recent connection history (Linux/macOS)
#   _ping_check              — single-host ICMP check
#   _json_escape             — escape string for JSON output
#
# History file: ~/.cache/ssh-manager-history (last 20 unique entries)
# ============================================================================

_term_width() {
    tput cols 2>/dev/null || echo "${COLUMNS:-80}"
}

_SSHM_HISTORY_FILE="${HOME}/.cache/ssh-manager-history"

_record_connection() {
    local name="$1" host="$2"
    mkdir -p "$(dirname "$_SSHM_HISTORY_FILE")" 2>/dev/null
    local entry tmp_file
    entry="${name}|${host}|$(date +%s)"
    tmp_file="${_SSHM_HISTORY_FILE}.tmp.$$"
    if [[ -f "$_SSHM_HISTORY_FILE" ]]; then
        awk -F'|' -v n="$name" -v h="$host" '!($1 == n && $2 == h)' "$_SSHM_HISTORY_FILE" 2>/dev/null > "$tmp_file" || true
    else
        : > "$tmp_file"
    fi
    printf '%s\n' "$entry" >> "$tmp_file"
    tail -20 "$tmp_file" > "${_SSHM_HISTORY_FILE}.new.$$" && mv -f "${_SSHM_HISTORY_FILE}.new.$$" "$_SSHM_HISTORY_FILE"
    rm -f "$tmp_file"
}

_get_recent() {
    if [[ -f "$_SSHM_HISTORY_FILE" ]]; then
        if command -v tac &>/dev/null; then
            tac "$_SSHM_HISTORY_FILE" 2>/dev/null | head -10
        elif tail -r "$_SSHM_HISTORY_FILE" &>/dev/null; then
            tail -r "$_SSHM_HISTORY_FILE" 2>/dev/null | head -10
        else
            awk '{lines[NR]=$0} END{for(i=NR;i>=1;i--) print lines[i]}' "$_SSHM_HISTORY_FILE" | head -10
        fi
    fi
}

_ping_check() {
    local host="$1"
    if [[ "$(uname)" == "Darwin" ]]; then
        ping -c 1 -t 1 "$host" &>/dev/null
    else
        ping -c 1 -W 1 "$host" &>/dev/null
    fi
}

_json_escape() {
    local s="$1"
    s="${s//\\/\\\\}"
    s="${s//\"/\\\"}"
    s="${s//$'\t'/\\t}"
    s="${s//$'\r'/\\r}"
    s="${s//$'\n'/\\n}"
    printf '%s' "$s"
}
