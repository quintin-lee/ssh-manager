#!/usr/bin/env bats

load test_helper

setup() {
    TEST_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    SSH_MANAGER_SCRIPT="${TEST_DIR}/../bin/sshm.sh"
    WORK_DIR="${BATS_TMPDIR}/sshm-features-$$"
    mkdir -p "$WORK_DIR"
    source "${TEST_DIR}/../bin/sshm.sh"
}

teardown() {
    rm -rf "$WORK_DIR"
}

@test "yaml roundtrip preserves quotes, backslashes, colons, and hashes" {
    local cfg="${WORK_DIR}/roundtrip.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" 'my:"node\1' "Ops:1" "10.0.0.3" "2222" "bob" "pass" 'p"\s#1' "" 'tag1,tag2'

    read_node_info "$cfg" 1
    [[ "$NODE_NAME" == 'my:"node\1' ]]
    [[ "$NODE_GROUP" == "Ops:1" ]]
    [[ "$NODE_PASS" == 'p"\s#1' ]]
    [[ "$NODE_TAGS" == "tag1,tag2" ]]

    get_all_nodes "$cfg"
    [[ ${#NODES_ARRAY[@]} -eq 1 ]]
    IFS='|' read -r _id g_name g_group _host _port _type _tags <<<"${NODES_ARRAY[0]}"
    [[ "$g_name" == 'my:"node\1' ]]
    [[ "$g_group" == "Ops:1" ]]
}

@test "get_all_nodes filters by #tag and keyword" {
    local cfg="${WORK_DIR}/tags.yaml"
    cat > "$cfg" << 'EOF'
nodes:
  - name: web-prod
    group: Prod
    host: 10.0.0.1
    port: 22
    user: root
    type: pass
    pass: ""
    keypath: ""
    tags: "web,prod"
  - name: db-prod
    group: Prod
    host: 10.0.0.2
    port: 22
    user: root
    type: pass
    pass: ""
    keypath: ""
    tags: "db,prod"
EOF

    get_all_nodes "$cfg" "#web" ""
    [[ ${#NODES_ARRAY[@]} -eq 1 ]]
    [[ "${NODES_ARRAY[0]}" == *"web-prod"* ]]

    get_all_nodes "$cfg" "#prod db" ""
    [[ ${#NODES_ARRAY[@]} -eq 1 ]]
    [[ "${NODES_ARRAY[0]}" == *"db-prod"* ]]
}

@test "sshm --list --format json produces valid escaped JSON" {
    local cfg="${WORK_DIR}/json.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" 'web:"1"\a' "Grp:1" "10.0.0.1" "22" "root" "pass" "" "" 't"1'

    run bash "${SSH_MANAGER_SCRIPT}" --config "$cfg" --list --format json
    [[ "$status" -eq 0 ]]
    if command -v python3 >/dev/null 2>&1; then
        printf '%s\n' "$output" | python3 -m json.tool >/dev/null
    else
        [[ "$output" == *'"name":"web:\"1\"\\a"'* ]]
    fi
}

@test "sshm --import-ssh-config resets Port/User per host and skips wildcards" {
    local ssh_cfg="${WORK_DIR}/ssh_config"
    local cfg="${WORK_DIR}/imported.yaml"
    echo "nodes:" > "$cfg"
    cat > "$ssh_cfg" << 'EOF'
Host *
    ServerAliveInterval 60

Host alpha
    HostName 10.0.0.1
    Port 2222
    User alice
    IdentityFile ~/.ssh/id_alpha

Host beta
    HostName 10.0.0.2
EOF

    run bash "${SSH_MANAGER_SCRIPT}" --config "$cfg" --import-ssh-config "$ssh_cfg"
    [[ "$status" -eq 0 ]]

    read_node_info "$cfg" 1
    [[ "$NODE_NAME" == "alpha" ]]
    [[ "$NODE_PORT" == "2222" ]]
    [[ "$NODE_USER" == "alice" ]]
    [[ "$NODE_TYPE" == "key" ]]
    [[ "$NODE_KEYPATH" == "~/.ssh/id_alpha" ]]

    read_node_info "$cfg" 2
    [[ "$NODE_NAME" == "beta" ]]
    [[ "$NODE_PORT" == "22" ]]
    [[ "$NODE_USER" == "root" ]]
    [[ "$NODE_TYPE" == "pass" ]]
}

@test "sshm --export-ssh-config includes User and IdentityFile" {
    local cfg="${WORK_DIR}/export.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "bastion" "Sec" "1.2.3.4" "2222" "jumper" "key" "" "~/.ssh/bastion" ""

    run bash "${SSH_MANAGER_SCRIPT}" --config "$cfg" --export-ssh-config
    [[ "$status" -eq 0 ]]
    [[ "$output" == *"Host bastion"* ]]
    [[ "$output" == *"User jumper"* ]]
    [[ "$output" == *"IdentityFile ~/.ssh/bastion"* ]]
}

@test "_sshm_resolve_pass and _sshm_expand_path resolve env vars and tilde" {
    export SSHM_TEST_SECRET="s3cr3t!"
    [[ "$(_sshm_resolve_pass "(env:SSHM_TEST_SECRET)")" == "s3cr3t!" ]]
    [[ "$(_sshm_resolve_pass '${SSHM_TEST_SECRET}')" == "s3cr3t!" ]]
    [[ "$(_sshm_resolve_pass "plain")" == "plain" ]]
    unset SSHM_TEST_SECRET

    [[ "$(_sshm_expand_path "~")" == "$HOME" ]]
    [[ "$(_sshm_expand_path "~/.ssh/id_rsa")" == "${HOME}/.ssh/id_rsa" ]]
    [[ "$(_sshm_expand_path "/etc/ssh/key")" == "/etc/ssh/key" ]]
}

@test "_resolve_config uses user config by default and honors explicit env override" {
    local fake_home="${WORK_DIR}/home"
    mkdir -p "${fake_home}/.config/ssh-manager"
    local user_cfg="${fake_home}/.config/ssh-manager/config.yaml"
    echo "nodes:" > "$user_cfg"
    local explicit_cfg="${WORK_DIR}/etc_like.yaml"
    echo "nodes:" > "$explicit_cfg"

    local resolved
    resolved=$(HOME="$fake_home" SSH_MANAGER_CONFIG="" _SSHM_CONF_ARG="" bash -c "
        source '${TEST_DIR}/../bin/sshm.sh'
        _resolve_config
        echo \"\$_SSHM_CONF\"
    ")
    [[ "$resolved" == "$user_cfg" ]]

    resolved=$(HOME="$fake_home" SSH_MANAGER_CONFIG="$explicit_cfg" _SSHM_CONF_ARG="" bash -c "
        source '${TEST_DIR}/../bin/sshm.sh'
        _resolve_config
        echo \"\$_SSHM_CONF\"
    ")
    [[ "$resolved" == "$explicit_cfg" ]]
}

@test "_pad_right aligns CJK and ANSI colored strings by visual width" {
    local padded
    padded=$(_pad_right "生产" 6)
    [[ "$padded" == "生产  " ]]

    padded=$(_pad_right $'\033[31mabc\033[0m' 6)
    [[ "$padded" == $'\033[31mabc\033[0m   ' ]]
}

@test "_record_connection deduplicates by name+host and _get_recent orders latest first" {
    export _SSHM_HISTORY_FILE="${WORK_DIR}/history"
    _record_connection "web1" "10.0.0.1"
    _record_connection "db1" "10.0.0.2"
    _record_connection "web1" "10.0.0.1"

    [[ "$(wc -l < "$_SSHM_HISTORY_FILE" | tr -d ' ')" -eq 2 ]]
    local latest
    latest=$(_get_recent | head -n 1)
    [[ "$latest" == web1\|10.0.0.1\|* ]]
}

@test "_backup_config rotates old backups keeping at most 5" {
    _SSHM_CONF="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$_SSHM_CONF"
    local i
    for i in 1 2 3 4 5 6 7; do
        cp "$_SSHM_CONF" "${_SSHM_CONF}.bak.$((1700000000 + i))"
    done
    _backup_config
    local count
    count=$(find "$WORK_DIR" -name "config.yaml.bak.*" | wc -l | tr -d ' ')
    [[ "$count" -le 5 ]]
}

@test "_truncate_plain_var and _highlight_match_var preserve case" {
    _truncate_plain_var "VeryLongServerName" 10
    [[ "$_TRUNC_OUT" == "VeryLongS…" ]]

    _highlight_match_var "Production-Web" "prod"
    [[ "$_HL_OUT" == $'\033[7mProd\033[0muction-Web' ]]
}

@test "sanitize_yaml_value quotes YAML indicators and flattens newlines" {
    local out
    out=$(sanitize_yaml_value "-leading")
    [[ "$out" == '"-leading"' ]]

    out=$(sanitize_yaml_value $'line1\nline2')
    [[ "$out" == "line1 line2" ]]
}

@test "sourced inside function keeps _SSHM_PING_PID and _SSHM_THEMES associative for IP hosts" {
    local cfg="${WORK_DIR}/ip.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "ipnode" "Prod" "10.252.216.21" "22" "root" "pass" "pw" "" ""
    _SSHM_CONF="$cfg"
    _SSHM_CONF_DIRTY=1
    _render_list 0 "" 1 >/dev/null
    _cleanup_ping_jobs
    [[ -n "${_SSHM_THEMES[dracula]:-}" ]]
    [[ -n "${_SSHM_PING_STATUS[10.252.216.21]:-}" ]]
}
