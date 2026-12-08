setup() {
    TEST_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    if [[ -n "${SSHM_BIN:-}" && -x "${SSHM_BIN}" ]]; then
        :
    elif [[ -x "${TEST_DIR}/../target/release/sshm" ]]; then
        SSHM_BIN="${TEST_DIR}/../target/release/sshm"
    elif [[ -x "${TEST_DIR}/../target/debug/sshm" ]]; then
        SSHM_BIN="${TEST_DIR}/../target/debug/sshm"
    elif command -v sshm >/dev/null 2>&1; then
        SSHM_BIN="$(command -v sshm)"
    else
        SSHM_BIN="${TEST_DIR}/../target/release/sshm"
    fi
    export SSHM_BIN
}

load_test_fixture() {
    local fixture="$1"
    echo "${TEST_DIR}/fixtures/${fixture}"
}
