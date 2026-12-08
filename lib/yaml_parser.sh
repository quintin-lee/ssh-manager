#!/usr/bin/env bash
# ============================================================================
# yaml_parser.sh — YAML config file parser
#
# Parses the YAML config into globals used by the TUI and CLI. Handles
# multi-line YAML node entries, quoted/escaped values, inline comments,
# and #tag / keyword filtering.
#
# Key functions:
#   _trim            — strip leading/trailing whitespace
#   _yaml_unquote    — strip inline comments, surrounding quotes, unescape
#   read_node_info   — load a single node by 1-based ID into NODE_* globals
#   get_all_nodes    — populate NODES_ARRAY with filtered node pipe records
#
# NODES_ARRAY record format:
#   id|name|group|host|port|type|tags
# ============================================================================

# Trim leading and trailing whitespace from a string (pure bash)
_trim() {
    local var="$1"
    var="${var#"${var%%[![:space:]]*}"}"
    var="${var%"${var##*[![:space:]]}"}"
    printf '%s' "$var"
}

# Unquote and unescape a YAML scalar value, stripping unquoted inline comments.
_yaml_unquote() {
    local val
    val=$(_trim "$1")
    [[ -z "$val" ]] && return 0

    local first="${val:0:1}"
    if [[ "$first" == '"' ]]; then
        # Extract double-quoted string up to matching unescaped '"'
        local inner="" i=1 len=${#val} ch next closed=0
        while (( i < len )); do
            ch="${val:i:1}"
            if [[ "$ch" == "\\" ]] && (( i + 1 < len )); then
                next="${val:i+1:1}"
                if [[ "$next" == '"' || "$next" == "\\" ]]; then
                    inner+="$next"
                    ((i += 2))
                    continue
                fi
            elif [[ "$ch" == '"' ]]; then
                closed=1
                break
            fi
            inner+="$ch"
            ((++i))
        done
        if [[ $closed -eq 1 ]]; then
            printf '%s' "$inner"
            return 0
        fi
    elif [[ "$first" == "'" ]]; then
        local inner="" i=1 len=${#val} ch next closed=0
        while (( i < len )); do
            ch="${val:i:1}"
            if [[ "$ch" == "'" ]]; then
                if (( i + 1 < len )) && [[ "${val:i+1:1}" == "'" ]]; then
                    inner+="'"
                    ((i += 2))
                    continue
                fi
                closed=1
                break
            fi
            inner+="$ch"
            ((++i))
        done
        if [[ $closed -eq 1 ]]; then
            printf '%s' "$inner"
            return 0
        fi
    else
        # Unquoted value: strip trailing " # comment"
        if [[ "$val" =~ ^(.*[^[:space:]])[[:space:]]+#.*$ ]]; then
            val=$(_trim "${BASH_REMATCH[1]}")
        elif [[ "$val" == \#* ]]; then
            val=""
        fi
    fi

    printf '%s' "$val"
}

# Check if a parsed node matches keyword/tag filters and group filter.
_node_matches_filter() {
    local name="$1" group="$2" host="$3" tags="$4" filter_key="$5" group_filter="$6"

    if [[ -n "$group_filter" && "$group" != "$group_filter" ]]; then
        return 1
    fi

    [[ -z "$filter_key" ]] && return 0

    local name_lc="${name,,}" host_lc="${host,,}" tags_lc="${tags,,}"
    local word tag
    for word in $filter_key; do
        if [[ "$word" == \#* ]]; then
            tag="${word#\#}"
            [[ -z "$tag" ]] && continue
            [[ ",${tags_lc}," != *",${tag},"* ]] && return 1
        else
            if [[ "$name_lc" != *"$word"* && "$host_lc" != *"$word"* ]]; then
                return 1
            fi
        fi
    done
    return 0
}

read_node_info() {
    local conf="$1"
    local id="${2:-0}"
    unset NODE_NAME NODE_GROUP NODE_HOST NODE_PORT NODE_USER NODE_TYPE NODE_PASS NODE_KEYPATH NODE_TAGS

    if [[ ! -f "$conf" || ! "$id" =~ ^[0-9]+$ || "$id" -le 0 ]]; then
        export NODE_NAME="" NODE_GROUP="Default" NODE_HOST="" NODE_PORT="22"
        export NODE_USER="" NODE_TYPE="pass" NODE_PASS="" NODE_KEYPATH="" NODE_TAGS=""
        return 0
    fi

    local in_node=0 current_id=0
    local _name="" _group="" _host="" _port="22" _user="" _type="pass" _pass="" _keypath="" _tags=""

    while IFS= read -r line || [[ -n "$line" ]]; do
        if [[ "$line" =~ ^[[:space:]]*-[[:space:]]*name:[[:space:]]*(.*)$ ]]; then
            ((++current_id))
            if [[ $current_id -eq $id ]]; then
                in_node=1
                _name=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ $in_node -eq 1 ]]; then
                break
            else
                in_node=0
            fi
            continue
        fi

        if [[ $in_node -eq 1 ]]; then
            if [[ "$line" =~ ^[[:space:]]*group:[[:space:]]*(.*)$ ]]; then
                _group=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*host:[[:space:]]*(.*)$ ]]; then
                _host=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*port:[[:space:]]*(.*)$ ]]; then
                _port=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*user:[[:space:]]*(.*)$ ]]; then
                _user=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*type:[[:space:]]*(.*)$ ]]; then
                _type=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*pass:[[:space:]]*(.*)$ ]]; then
                _pass=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*keypath:[[:space:]]*(.*)$ ]]; then
                _keypath=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*tags:[[:space:]]*(.*)$ ]]; then
                _tags=$(_yaml_unquote "${BASH_REMATCH[1]}")
                _tags="${_tags// /}"
            fi
        fi
    done <"$conf"

    export NODE_NAME="${_name:-}"
    export NODE_GROUP="${_group:-Default}"
    export NODE_HOST="${_host:-}"
    export NODE_PORT="${_port:-22}"
    export NODE_USER="${_user:-}"
    export NODE_TYPE="${_type:-pass}"
    export NODE_PASS="${_pass:-}"
    export NODE_KEYPATH="${_keypath:-}"
    export NODE_TAGS="${_tags:-}"
}

get_all_nodes() {
    local conf="$1"
    local filter_key="${2:-}"
    filter_key="${filter_key,,}"
    local group_filter="${3:-}"
    unset NODES_ARRAY
    NODES_ARRAY=()

    if [[ ! -f "$conf" ]]; then
        return 0
    fi

    local current_id=0
    local node_name="" node_group="Default" node_host="" node_port="22" node_type="pass" node_tags=""
    local in_node=0
    local _nodes=()

    while IFS= read -r line || [[ -n "$line" ]]; do
        if [[ "$line" =~ ^[[:space:]]*-[[:space:]]*name:[[:space:]]*(.*)$ ]]; then
            if [[ $in_node -eq 1 && -n "$node_name" ]]; then
                if _node_matches_filter "$node_name" "$node_group" "$node_host" "$node_tags" "$filter_key" "$group_filter"; then
                    _nodes+=("$current_id|$node_name|$node_group|$node_host|$node_port|$node_type|$node_tags")
                fi
            fi

            ((++current_id))
            in_node=1
            node_name=$(_yaml_unquote "${BASH_REMATCH[1]}")
            node_group="Default"
            node_host=""
            node_port="22"
            node_type="pass"
            node_tags=""
            continue
        fi

        if [[ $in_node -eq 1 ]]; then
            if [[ "$line" =~ ^[[:space:]]*group:[[:space:]]*(.*)$ ]]; then
                node_group=$(_yaml_unquote "${BASH_REMATCH[1]}")
                [[ -z "$node_group" ]] && node_group="Default"
            elif [[ "$line" =~ ^[[:space:]]*host:[[:space:]]*(.*)$ ]]; then
                node_host=$(_yaml_unquote "${BASH_REMATCH[1]}")
            elif [[ "$line" =~ ^[[:space:]]*port:[[:space:]]*(.*)$ ]]; then
                node_port=$(_yaml_unquote "${BASH_REMATCH[1]}")
                [[ -z "$node_port" ]] && node_port="22"
            elif [[ "$line" =~ ^[[:space:]]*type:[[:space:]]*(.*)$ ]]; then
                node_type=$(_yaml_unquote "${BASH_REMATCH[1]}")
                [[ -z "$node_type" ]] && node_type="pass"
            elif [[ "$line" =~ ^[[:space:]]*tags:[[:space:]]*(.*)$ ]]; then
                node_tags=$(_yaml_unquote "${BASH_REMATCH[1]}")
                node_tags="${node_tags// /}"
            fi
        fi
    done <"$conf"

    if [[ $in_node -eq 1 && -n "$node_name" ]]; then
        if _node_matches_filter "$node_name" "$node_group" "$node_host" "$node_tags" "$filter_key" "$group_filter"; then
            _nodes+=("$current_id|$node_name|$node_group|$node_host|$node_port|$node_type|$node_tags")
        fi
    fi

    # shellcheck disable=SC2034
    NODES_ARRAY=("${_nodes[@]}")
}
