#!/usr/bin/env bats

load test_helper

@test "sshm --version exits 0" {
    local expected
    expected="SSH Manager v$(cat "${TEST_DIR}/../VERSION")"
    run "${SSHM_BIN}" --version
    [[ "$status" -eq 0 ]]
    [[ "$output" == "$expected" ]]
}

@test "sshm --help exits 0" {
    run "${SSHM_BIN}" --help
    [[ "$status" -eq 0 ]]
    [[ "$output" == *"SSH Manager"* ]]
}

@test "sshm -h exits 0" {
    run "${SSHM_BIN}" -h
    [[ "$status" -eq 0 ]]
}

@test "sshm -v exits 0" {
    run "${SSHM_BIN}" -v
    [[ "$status" -eq 0 ]]
}

@test "sshm --unknown exits 1" {
    run "${SSHM_BIN}" --unknown
    [[ "$status" -eq 1 ]]
}

@test "sshm --config without value exits 1" {
    run "${SSHM_BIN}" --config
    [[ "$status" -eq 1 ]]
}

@test "sshm --config with valid file loads config" {
    local config_file
    config_file="$(load_test_fixture sample_config.yaml)"

    run "${SSHM_BIN}" --config "$config_file" --version
    [[ "$status" -eq 0 ]]
}

@test "sshm --format json --list works regardless of flag order" {
    local config_file
    config_file="$(load_test_fixture sample_config.yaml)"

    run "${SSHM_BIN}" --config "$config_file" --format json --list
    [[ "$status" -eq 0 ]]
    [[ "$output" == *'"name":"server1"'* ]]
}

@test "sshm --list --format invalid exits 1" {
    local config_file
    config_file="$(load_test_fixture sample_config.yaml)"

    run "${SSHM_BIN}" --config "$config_file" --list --format xml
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
    run "${SSHM_BIN}" --config "$cfg" --import-ssh-config "$ssh_cfg"
    [[ "$status" -eq 0 ]]

    run "${SSHM_BIN}" --config "$cfg" --list --format json
    [[ "$status" -eq 0 ]]
    [[ "$output" == *'"name":"existing"'* ]]
    [[ "$output" == *'"name":"fresh"'* ]]
    [[ "$output" == *'"port":2200'* ]]

    run "${SSHM_BIN}" --config "$cfg" --export-ssh-config
    [[ "$status" -eq 0 ]]
    [[ "$output" == *"User ops"* ]]
    rm -rf "$work"
}
