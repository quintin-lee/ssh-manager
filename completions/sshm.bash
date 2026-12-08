#!/usr/bin/env bash
# shellcheck disable=SC2207  # COMPREPLY array assignment is standard completion pattern
_sshm_completion() {
    local cur prev opts
    COMPREPLY=()
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"

    case "$prev" in
        --config|--import-ssh-config)
            COMPREPLY=($(compgen -f -- "$cur"))
            return 0
            ;;
        --format)
            COMPREPLY=($(compgen -W "text json" -- "$cur"))
            return 0
            ;;
    esac

    if [[ "$cur" == -* ]]; then
        opts="--help -h --version -v --config --validate --import-ssh-config --export-ssh-config --list --format"
        COMPREPLY=($(compgen -W "$opts" -- "$cur"))
        return 0
    fi

    local conf=""
    if [[ -n "${SSH_MANAGER_CONFIG:-}" && -f "$SSH_MANAGER_CONFIG" ]]; then
        conf="$SSH_MANAGER_CONFIG"
    elif [[ -f "${HOME}/.config/ssh-manager/config.yaml" ]]; then
        conf="${HOME}/.config/ssh-manager/config.yaml"
    elif [[ -f /etc/ssh-manager/config.yaml ]]; then
        conf="/etc/ssh-manager/config.yaml"
    elif [[ -f ./config.yaml ]]; then
        conf="./config.yaml"
    fi

    if [[ -n "$conf" && -f "$conf" ]]; then
        local nodes
        nodes=$(grep -E '^\s*-?\s*name:\s*' "$conf" 2>/dev/null | sed 's/.*name:\s*//;s/^"//;s/"$//;s/^'\''//;s/'\''$//')
        COMPREPLY=($(compgen -W "$nodes" -- "$cur"))
    fi
}

complete -F _sshm_completion sshm
