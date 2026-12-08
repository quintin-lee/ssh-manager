#!/usr/bin/env bats

load test_helper

setup() {
    TEST_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    WORK_DIR="${BATS_TMPDIR}/sshm-delete-test-$$"
    mkdir -p "$WORK_DIR"
    CONFIG_FILE="${WORK_DIR}/config.yaml"

    cat > "$CONFIG_FILE" << 'EOF'
nodes:
  - name: keep1
    group: Default
    host: 10.0.0.1
    port: 22
    user: root
    type: pass
    pass: ""
    keypath: ""
  - name: delete-me
    group: Staging
    host: 10.0.0.2
    port: 22
    user: admin
    type: key
    pass: ""
    keypath: "/tmp/key"
  - name: keep2
    group: Production
    host: 10.0.0.3
    port: 22
    user: deploy
    type: pass
    pass: "secret"
    keypath: ""
EOF

    source "${TEST_DIR}/../bin/sshm.sh"
    _SSHM_CONF="$CONFIG_FILE"
    sleep() { :; }
}

teardown() {
    rm -rf "$WORK_DIR"
}

@test "perform_delete removes middle node correctly" {
    perform_delete 2 <<< "y"

    get_all_nodes "$CONFIG_FILE"
    [[ ${#NODES_ARRAY[@]} -eq 2 ]]

    get_all_nodes "$CONFIG_FILE" "delete-me"
    [[ ${#NODES_ARRAY[@]} -eq 0 ]]

    get_all_nodes "$CONFIG_FILE" "keep1"
    [[ ${#NODES_ARRAY[@]} -eq 1 ]]

    get_all_nodes "$CONFIG_FILE" "keep2"
    [[ ${#NODES_ARRAY[@]} -eq 1 ]]
}

@test "perform_delete on non-existent id fails without modifying config" {
    local before
    before=$(cat "$CONFIG_FILE")

    run perform_delete 99
    [[ "$status" -ne 0 ]]
    [[ "$(cat "$CONFIG_FILE")" == "$before" ]]
}

@test "perform_delete on first node works" {
    perform_delete 1 <<< "y"

    get_all_nodes "$CONFIG_FILE"
    [[ ${#NODES_ARRAY[@]} -eq 2 ]]

    get_all_nodes "$CONFIG_FILE" "keep1"
    [[ ${#NODES_ARRAY[@]} -eq 0 ]]
}

@test "perform_delete on only node leaves empty nodes header" {
    local single="${WORK_DIR}/single.yaml"
    cat > "$single" << 'EOF'
nodes:
  - name: only
    host: 1.2.3.4
    user: root
EOF
    _SSHM_CONF="$single"
    perform_delete 1 <<< "y"

    grep -q "^nodes:" "$single"
    get_all_nodes "$single"
    [[ ${#NODES_ARRAY[@]} -eq 0 ]]
}

@test "_undo_delete restores last deleted node" {
    perform_delete 2 <<< "y"
    get_all_nodes "$CONFIG_FILE"
    [[ ${#NODES_ARRAY[@]} -eq 2 ]]

    _undo_delete
    get_all_nodes "$CONFIG_FILE"
    [[ ${#NODES_ARRAY[@]} -eq 3 ]]

    get_all_nodes "$CONFIG_FILE" "delete-me"
    [[ ${#NODES_ARRAY[@]} -eq 1 ]]
}
