#!/usr/bin/env bats

load test_helper

setup() {
    TEST_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    source "${TEST_DIR}/../lib/node_cmd.sh"
}

@test "sanitize: plain string passes through" {
    result=$(sanitize_yaml_value "hello")
    [[ "$result" == "hello" ]]
}

@test "sanitize: value with colon gets quoted" {
    result=$(sanitize_yaml_value "host:port")
    [[ "$result" == '"host:port"' ]]
}

@test "sanitize: value with hash gets quoted" {
    result=$(sanitize_yaml_value "some # comment")
    [[ "$result" == '"some # comment"' ]]
}

@test "sanitize: leading space triggers quoting" {
    result=$(sanitize_yaml_value " starts with space")
    [[ "$result" == '" starts with space"' ]]
}

@test "sanitize: internal double quotes are escaped" {
    result=$(sanitize_yaml_value 'he"llo')
    [[ "$result" == '"he\"llo"' ]]
}

@test "sanitize: backslashes are escaped" {
    result=$(sanitize_yaml_value 'path\to\file')
    [[ "$result" == '"path\\to\\file"' ]]
}

@test "sanitize: IP address passes through unquoted" {
    result=$(sanitize_yaml_value "192.168.1.1")
    [[ "$result" == "192.168.1.1" ]]
}

@test "sanitize: simple name passes through" {
    result=$(sanitize_yaml_value "production-server")
    [[ "$result" == "production-server" ]]
}
