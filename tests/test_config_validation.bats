#!/usr/bin/env bats

load test_helper

setup() {
    TEST_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    if [[ -n "${SSHM_BIN:-}" && -x "${SSHM_BIN}" ]]; then
        :
    elif [[ -x "${TEST_DIR}/../target/release/sshm" ]]; then
        SSHM_BIN="${TEST_DIR}/../target/release/sshm"
    else
        SSHM_BIN="${TEST_DIR}/../target/debug/sshm"
    fi
    WORK_DIR="${BATS_TMPDIR}/sshm-test-$$"
    mkdir -p "$WORK_DIR"
}

teardown() {
    rm -rf "$WORK_DIR"
}

@test "nodes section with required fields is valid" {
    local config="${WORK_DIR}/valid.yaml"
    cat > "$config" << 'EOF'
nodes:
  - name: test
    host: 127.0.0.1
    user: root
EOF
    run "${SSHM_BIN}" --config "$config" --validate
    [[ "$status" -eq 0 ]]
}

@test "empty nodes section is still valid config" {
    local config="${WORK_DIR}/empty_nodes.yaml"
    cat > "$config" << 'EOF'
nodes:
EOF
    run "${SSHM_BIN}" --config "$config" --validate
    [[ "$status" -eq 0 ]]
}

@test "missing nodes header is invalid" {
    local config="${WORK_DIR}/invalid.yaml"
    cat > "$config" << 'EOF'
  - name: test
    host: 127.0.0.1
EOF
    run "${SSHM_BIN}" --config "$config" --validate
    [[ "$status" -eq 1 ]]
}

@test "config with trailing whitespace parses correctly" {
    local config="${WORK_DIR}/trailing_ws.yaml"
    cat > "$config" << 'EOF'
nodes:
  - name: test  
    group: Default   
    host: 127.0.0.1   
    port: 22   
    user: root   
    type: pass   
    pass: "secret"   
    keypath: ""   
EOF
    run "${SSHM_BIN}" --config "$config" --validate
    [[ "$status" -eq 0 ]]
    [[ "$output" == *"1 nodes"* ]]
}

@test "port validation rejects invalid values" {
    local cfg_zero="${WORK_DIR}/zero_port.yaml"
    cat > "$cfg_zero" << 'EOF'
nodes:
  - name: test
    host: 127.0.0.1
    port: 0
EOF
    run "${SSHM_BIN}" --config "$cfg_zero" --validate
    [[ "$status" -eq 1 ]]

    local cfg_big="${WORK_DIR}/big_port.yaml"
    cat > "$cfg_big" << 'EOF'
nodes:
  - name: test
    host: 127.0.0.1
    port: 99999
EOF
    run "${SSHM_BIN}" --config "$cfg_big" --validate
    [[ "$status" -eq 1 ]]
}

@test "list returns empty JSON array for empty or header-only config" {
    local empty_cfg="${WORK_DIR}/empty.yaml"
    echo "" > "$empty_cfg"
    run "${SSHM_BIN}" --config "$empty_cfg" --list --format json
    [[ "$status" -eq 0 ]]
    [[ "$output" != *'"id":'* ]]

    local hdr_cfg="${WORK_DIR}/only_header.yaml"
    echo "nodes:" > "$hdr_cfg"
    run "${SSHM_BIN}" --config "$hdr_cfg" --list --format json
    [[ "$status" -eq 0 ]]
    [[ "$output" != *'"id":'* ]]
}

@test "sshm --validate exits 0 for valid config" {
    local config="${WORK_DIR}/valid_validate.yaml"
    cat > "$config" << 'EOF'
nodes:
  - name: test
    host: 127.0.0.1
    user: root
EOF
    run env SSH_MANAGER_CONFIG="${config}" "${SSHM_BIN}" --validate
    [[ "$status" -eq 0 ]]
    [[ "$output" =~ "Config valid" ]]
}

@test "sshm --validate exits 1 for missing file" {
    local config="${WORK_DIR}/missing.yaml"
    run env SSH_MANAGER_CONFIG="${config}" "${SSHM_BIN}" --validate
    [[ "$status" -eq 1 ]]
    [[ "$output" =~ "Config file not found" ]]
    [[ ! -f "$config" ]]
}

@test "sshm --validate exits 1 for config missing nodes header" {
    local config="${WORK_DIR}/no_header.yaml"
    echo "something: else" > "$config"
    run env SSH_MANAGER_CONFIG="${config}" "${SSHM_BIN}" --validate
    [[ "$status" -eq 1 ]]
    [[ "$output" =~ "Config missing nodes: header" ]]
}
