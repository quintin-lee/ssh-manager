function __sshm_nodes
    set -l conf ""
    if test -n "$SSH_MANAGER_CONFIG" -a -f "$SSH_MANAGER_CONFIG"
        set conf "$SSH_MANAGER_CONFIG"
    else if test -f "$HOME/.config/ssh-manager/config.yaml"
        set conf "$HOME/.config/ssh-manager/config.yaml"
    else if test -f /etc/ssh-manager/config.yaml
        set conf "/etc/ssh-manager/config.yaml"
    else if test -f ./config.yaml
        set conf "./config.yaml"
    end
    if test -n "$conf" -a -f "$conf"
        grep -E '^\s*-?\s*name:\s*' "$conf" 2>/dev/null | sed 's/.*name:\s*//;s/^"//;s/"$//;s/^'\''//;s/'\''$//'
    end
end

complete -c sshm -s h -l help -d "Show help message"
complete -c sshm -s v -l version -d "Show version information"
complete -c sshm -l config -r -d "Use specified config file"
complete -c sshm -l validate -d "Validate config file syntax"
complete -c sshm -l import-ssh-config -r -d "Import Host entries from SSH config"
complete -c sshm -l export-ssh-config -d "Export nodes to SSH config format"
complete -c sshm -l list -d "List nodes"
complete -c sshm -l format -x -a "text json" -d "Output format for --list"
complete -c sshm -f -a "(__sshm_nodes)" -d "Node name"
