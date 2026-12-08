#!/usr/bin/env bats

load test_helper

@test "sshm --version exits 0" {
    local expected
    expected="SSH Manager v$(cat "${TEST_DIR}/../VERSION")"
    run bash "${TEST_DIR}/../bin/sshm.sh" --version
    [[ "$status" -eq 0 ]]
    [[ "$output" == "$expected" ]]
}

@test "sshm --help exits 0" {
    run bash "${TEST_DIR}/../bin/sshm.sh" --help
    [[ "$status" -eq 0 ]]
    [[ "$output" == *"SSH Manager"* ]]
}

@test "sshm -h exits 0" {
    run bash "${TEST_DIR}/../bin/sshm.sh" -h
    [[ "$status" -eq 0 ]]
}

@test "sshm -v exits 0" {
    run bash "${TEST_DIR}/../bin/sshm.sh" -v
    [[ "$status" -eq 0 ]]
}

@test "sshm --unknown exits 1" {
    run bash "${TEST_DIR}/../bin/sshm.sh" --unknown
    [[ "$status" -eq 1 ]]
}

@test "sshm --config without value exits 1" {
    run bash "${TEST_DIR}/../bin/sshm.sh" --config
    [[ "$status" -eq 1 ]]
}

@test "sshm --config with valid file loads config" {
    local config_file
    config_file="$(load_test_fixture sample_config.yaml)"

    run bash "${TEST_DIR}/../bin/sshm.sh" --config "$config_file" --version
    [[ "$status" -eq 0 ]]
}

@test "sshm --format json --list works regardless of flag order" {
    local config_file
    config_file="$(load_test_fixture sample_config.yaml)"

    run bash "${TEST_DIR}/../bin/sshm.sh" --config "$config_file" --format json --list
    [[ "$status" -eq 0 ]]
    [[ "$output" == *'"name":"server1"'* ]]
}

@test "sshm --list --format invalid exits 1" {
    local config_file
    config_file="$(load_test_fixture sample_config.yaml)"

    run bash "${TEST_DIR}/../bin/sshm.sh" --config "$config_file" --list --format xml
    [[ "$status" -eq 1 ]]
}

@test "sshm --import-ssh-config inherits Host * defaults and skips duplicates" {
    local work="${BATS_TMPDIR}/sshm-cli-import-$$"
    mkdir -p "$work"
    local cfg="${work}/config.yaml"
    local ssh_cfg="${work}/ssh_config"
    cat > "$cfg" << 'EOF'
nodes:
  - name: existing
    group: Default
    host: 10.0.0.1
    port: 22
    user: root
    type: pass
    pass: ""
    keypath: ""
EOF
    cat > "$ssh_cfg" << 'EOF'
Host *
    User ops
    Port 2200

Host existing
    hostname 10.0.0.1

Host fresh
    hostname 10.0.0.2
EOF
    run bash "${TEST_DIR}/../bin/sshm.sh" --config "$cfg" --import-ssh-config "$ssh_cfg"
    [[ "$status" -eq 0 ]]
    source "${TEST_DIR}/../bin/sshm.sh"
    get_all_nodes "$cfg"
    [[ ${#NODES_ARRAY[@]} -eq 2 ]]
    read_node_info "$cfg" 2
    [[ "$NODE_NAME" == "fresh" ]]
    [[ "$NODE_USER" == "ops" ]]
    [[ "$NODE_PORT" == "2200" ]]
    rm -rf "$work"
}
