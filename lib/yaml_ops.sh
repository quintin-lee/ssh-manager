#!/usr/bin/env bash
# ============================================================================
# yaml_ops.sh — YAML serialization and mutation for node operations
#
# Generates YAML output blocks and safely mutates config.yaml without
# relying on GNU/BSD sed differences.
#
# Key functions:
#   _yaml_node_block   — generate YAML block for a single node
#   _yaml_delete_node  — remove a node by 1-based ID into a temp file
#   _yaml_append_node  — append a node block cleanly to config file
# ============================================================================

_yaml_node_block() {
    local name="$1" group="$2" host="$3" port="$4" user="$5" type="$6" pass="$7" keypath="$8" tags="$9"
    cat <<EOF
  - name: $(sanitize_yaml_value "$name")
    group: $(sanitize_yaml_value "$group")
    host: $(sanitize_yaml_value "$host")
    port: ${port}
    user: $(sanitize_yaml_value "$user")
    type: ${type}
    pass: $(sanitize_yaml_value "$pass")
    keypath: $(sanitize_yaml_value "$keypath")
    tags: $(sanitize_yaml_value "$tags")
EOF
}

_yaml_delete_node() {
    local conf="$1"
    local id=$2
    local tmp_file
    tmp_file=$(mktemp) || { _echo "${RED}错误：无法创建临时文件${RESET}" >&2; return 1; }

    local current_id=0 skip=0 has_nodes_hdr=0 prev_blank=0
    local -a out_lines=()

    while IFS= read -r line || [[ -n "$line" ]]; do
        if [[ "$line" =~ ^nodes:[[:space:]]*$ ]]; then
            has_nodes_hdr=1
        fi

        if [[ "$line" =~ ^[[:space:]]*-[[:space:]]*name:[[:space:]]* ]]; then
            ((++current_id))
            if [[ $current_id -eq $id ]]; then
                skip=1
                continue
            else
                skip=0
            fi
        elif [[ $skip -eq 1 ]]; then
            # Stop skipping if a new top-level key starts (non-indented, non-blank, non-comment)
            if [[ -n "$line" && ! "$line" =~ ^[[:space:]] && ! "$line" =~ ^# ]]; then
                skip=0
            else
                continue
            fi
        fi

        # Collapse consecutive blank lines
        if [[ "$line" =~ ^[[:space:]]*$ ]]; then
            if [[ $prev_blank -eq 1 ]]; then
                continue
            fi
            prev_blank=1
        else
            prev_blank=0
        fi
        out_lines+=("$line")
    done <"$conf"

    {
        if [[ $has_nodes_hdr -eq 0 ]]; then
            printf 'nodes:\n'
        fi
        if [[ ${#out_lines[@]} -gt 0 ]]; then
            printf '%s\n' "${out_lines[@]}"
        fi
    } >"$tmp_file"

    echo "$tmp_file"
}

_yaml_append_node() {
    local conf="$1"
    shift
    if [[ ! -s "$conf" ]]; then
        printf 'nodes:\n' >"$conf"
    else
        local last_char
        last_char=$(tail -c 1 "$conf" 2>/dev/null || true)
        if [[ -n "$last_char" ]]; then
            printf '\n' >>"$conf"
        fi
    fi
    _yaml_node_block "$@" >>"$conf"
}
