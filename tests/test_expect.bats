#!/usr/bin/env bats

load test_helper

setup() {
    TEST_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    WORK_DIR="${BATS_TMPDIR}/sshm-expect-$$"
    mkdir -p "${WORK_DIR}/bin" "${WORK_DIR}/home/.ssh"
    touch "${WORK_DIR}/home/.ssh/test_key"

    # Mock ssh binary that logs arguments and simulates interactive prompts
    cat > "${WORK_DIR}/bin/ssh" << 'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" > "${SSHM_MOCK_SSH_ARGS_FILE}"

case "${SSHM_MOCK_MODE:-pass_ok}" in
    pass_ok)
        printf "%s's password: " "${!#}"
        IFS= read -r pw
        printf '%s' "$pw" > "${SSHM_MOCK_SSH_INPUT_FILE}"
        printf "\nLast login: Mon Jan  1 00:00:00 2026\n"
        exit 0
        ;;
    pass_wrong)
        printf "user@host's password: "
        IFS= read -r _
        printf "\nPermission denied, please try again.\nuser@host's password: "
        exit 255
        ;;
    key_passphrase)
        printf "Enter passphrase for key: "
        IFS= read -r pp
        printf '%s' "$pp" > "${SSHM_MOCK_SSH_INPUT_FILE}"
        printf "\nLast login: Mon Jan  1 00:00:00 2026\n"
        exit 0
        ;;
    conn_refused)
        printf "ssh: connect to host 127.0.0.1 port 22: Connection refused\n"
        exit 255
        ;;
    no_last_login)
        printf "User Password: "
        IFS= read -r pw
        printf '%s' "$pw" > "${SSHM_MOCK_SSH_INPUT_FILE}"
        exit 0
        ;;
    upper_prompt)
        printf "Password: "
        IFS= read -r pw
        printf '%s' "$pw" > "${SSHM_MOCK_SSH_INPUT_FILE}"
        printf "\nLast login: Mon Jan  1 00:00:00 2026\n"
        exit 0
        ;;
esac
EOF
    chmod +x "${WORK_DIR}/bin/ssh"

    source "${TEST_DIR}/../bin/sshm.sh"
    export HOME="${WORK_DIR}/home"
    export PATH="${WORK_DIR}/bin:${PATH}"
    export SSHM_MOCK_SSH_ARGS_FILE="${WORK_DIR}/ssh_args.txt"
    export SSHM_MOCK_SSH_INPUT_FILE="${WORK_DIR}/ssh_input.txt"
    sleep() { :; }
}

teardown() {
    rm -rf "$WORK_DIR"
}

@test "expect ssh_connect sends password with special chars and succeeds" {
    if ! command -v expect >/dev/null 2>&1; then
        skip "expect not installed"
    fi
    local cfg="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "srv1" "Prod" "127.0.0.1" "2222" "alice" "pass" 'p$ss[1]"2\' "" ""
    _SSHM_CONF="$cfg"

    export SSHM_MOCK_MODE="pass_ok"
    run ssh_connect 1
    [[ "$status" -eq 0 ]]
    [[ "$(cat "$SSHM_MOCK_SSH_INPUT_FILE")" == 'p$ss[1]"2\' ]]
    [[ "$(cat "$SSHM_MOCK_SSH_ARGS_FILE")" == *"-p 2222 alice@127.0.0.1"* ]]
}

@test "expect ssh_connect returns 2 on wrong password" {
    if ! command -v expect >/dev/null 2>&1; then
        skip "expect not installed"
    fi
    local cfg="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "srv1" "Prod" "127.0.0.1" "22" "alice" "pass" "bad" "" ""
    _SSHM_CONF="$cfg"

    export SSHM_MOCK_MODE="pass_wrong"
    run ssh_connect 1
    [[ "$status" -eq 2 ]]
}

@test "expect ssh_connect expands tilde keypath and sends passphrase" {
    if ! command -v expect >/dev/null 2>&1; then
        skip "expect not installed"
    fi
    local cfg="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "srv-key" "Prod" "10.0.0.1" "22" "bob" "key" "my-phrase" "~/.ssh/test_key" ""
    _SSHM_CONF="$cfg"

    export SSHM_MOCK_MODE="key_passphrase"
    run ssh_connect 1
    [[ "$status" -eq 0 ]]
    [[ "$(cat "$SSHM_MOCK_SSH_INPUT_FILE")" == "my-phrase" ]]
    [[ "$(cat "$SSHM_MOCK_SSH_ARGS_FILE")" == *"-i ${WORK_DIR}/home/.ssh/test_key"* ]]
}

@test "expect ssh_connect returns 3 on connection refused" {
    if ! command -v expect >/dev/null 2>&1; then
        skip "expect not installed"
    fi
    local cfg="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "srv-down" "Prod" "127.0.0.1" "22" "root" "pass" "pw" "" ""
    _SSHM_CONF="$cfg"

    export SSHM_MOCK_MODE="conn_refused"
    run ssh_connect 1
    [[ "$status" -eq 3 ]]
}

@test "expect ssh_connect succeeds when server omits Last login" {
    if ! command -v expect >/dev/null 2>&1; then
        skip "expect not installed"
    fi
    local cfg="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "srv-nolast" "Prod" "127.0.0.1" "22" "root" "pass" "secret" "" ""
    _SSHM_CONF="$cfg"

    export SSHM_MOCK_MODE="no_last_login"
    run ssh_connect 1
    [[ "$status" -eq 0 ]]
    [[ "$(cat "$SSHM_MOCK_SSH_INPUT_FILE")" == "secret" ]]
}

@test "expect ssh_connect matches uppercase Password prompt" {
    if ! command -v expect >/dev/null 2>&1; then
        skip "expect not installed"
    fi
    local cfg="${WORK_DIR}/config.yaml"
    echo "nodes:" > "$cfg"
    _yaml_append_node "$cfg" "srv-upper" "Prod" "127.0.0.1" "22" "root" "pass" "secret2" "" ""
    _SSHM_CONF="$cfg"

    export SSHM_MOCK_MODE="upper_prompt"
    run ssh_connect 1
    [[ "$status" -eq 0 ]]
    [[ "$(cat "$SSHM_MOCK_SSH_INPUT_FILE")" == "secret2" ]]
}
