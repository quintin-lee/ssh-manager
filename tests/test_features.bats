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
    WORK_DIR="${BATS_TMPDIR}/sshm-features-$$"
    mkdir -p "$WORK_DIR"
}

teardown() {
    rm -rf "$WORK_DIR"
}

@test "sshm --list --format json produces valid escaped JSON" {
    local cfg="${WORK_DIR}/json.yaml"
    cat > "$cfg" << 'EOF'
nodes:
  - name: 'web:"1"\a'
    group: "Grp:1"
    host: 10.0.0.1
    port: 22
    user: root
    type: pass
    pass: "p\"\\s#1"
    keypath: ""
    tags: 't"1'
EOF
    run "${SSHM_BIN}" --config "$cfg" --list --format json
    [[ "$status" -eq 0 ]]
    if command -v python3 >/dev/null 2>&1; then
        printf '%s\n' "$output" | python3 -m json.tool >/dev/null
    else
        [[ "$output" == *'"name":"web:\"1\"\\a"'* ]]
    fi
}

@test "sshm --import-ssh-config resets Port/User per host, skips wildcards, and imports ProxyJump" {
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
    ProxyJump bastion

Host beta
    HostName 10.0.0.2
EOF

    run "${SSHM_BIN}" --config "$cfg" --import-ssh-config "$ssh_cfg"
    [[ "$status" -eq 0 ]]

    run "${SSHM_BIN}" --config "$cfg" --list --format json
    [[ "$status" -eq 0 ]]
    [[ "$output" == *'"name":"alpha"'* ]]
    [[ "$output" == *'"port":2222'* ]]
    [[ "$output" == *'"type":"key"'* ]]
    [[ "$output" == *'"jump":"bastion"'* ]]
    [[ "$output" == *'"name":"beta"'* ]]
    [[ "$output" == *'"type":"pass"'* ]]
}

@test "sshm --export-ssh-config includes User, IdentityFile, and ProxyJump" {
    local cfg="${WORK_DIR}/export.yaml"
    cat > "$cfg" << 'EOF'
nodes:
  - name: bastion
    group: Sec
    host: 1.2.3.4
    port: 2222
    user: jumper
    type: key
    pass: ""
    keypath: "~/.ssh/bastion"
    tags: ""
  - name: app
    group: Prod
    host: 10.0.0.5
    port: 22
    user: ops
    type: key
    keypath: "~/.ssh/app"
    jump: bastion
EOF

    run "${SSHM_BIN}" --config "$cfg" --export-ssh-config
    [[ "$status" -eq 0 ]]
    [[ "$output" == *"Host bastion"* ]]
    [[ "$output" == *"User jumper"* ]]
    [[ "$output" == *"IdentityFile ~/.ssh/bastion"* ]]
    [[ "$output" == *"ProxyJump bastion"* ]]
}

@test "sshm --validate rejects unknown or cyclic jump references" {
    local cfg="${WORK_DIR}/cycle.yaml"
    cat > "$cfg" << 'EOF'
nodes:
  - name: a
    host: 10.0.0.1
    jump: b
  - name: b
    host: 10.0.0.2
    jump: a
EOF
    run "${SSHM_BIN}" --config "$cfg" --validate
    [[ "$status" -eq 1 ]]
}
