# ============================================================================
# ssh_connect.tcl — Expect-based SSH auto-login helper
#
# Called from lib/ssh.sh via `expect -f` to automate SSH connections.
# Receives parameters strictly via environment variables (no script string
# interpolation) to prevent Tcl/command injection.
#
# Environment variables consumed:
#   SSH_USER   — SSH login username
#   SSH_HOST   — target hostname/IP
#   SSH_PORT   — target port (default 22)
#   SSH_PASS   — password or key passphrase (may be empty)
#   SSH_KEY    — path to SSH private key (may be empty)
#   SSH_TYPE   — authentication type: "pass" or "key"
#
# Exit codes:
#   0 — session ended normally (user exited shell)
#   1 — connection timeout
#   2 — authentication failed (wrong password/passphrase or permission denied)
#   3 — connection refused
#   4 — host unreachable
#   5 — host key verification failed
#   6 — DNS resolution failed
# ============================================================================
set timeout -1
set pass [expr {[info exists env(SSH_PASS)] ? $env(SSH_PASS) : ""}]
set host $env(SSH_HOST)
set port [expr {[info exists env(SSH_PORT)] && $env(SSH_PORT) ne "" ? $env(SSH_PORT) : "22"}]
set user [expr {[info exists env(SSH_USER)] && $env(SSH_USER) ne "" ? $env(SSH_USER) : "root"}]
set key  [expr {[info exists env(SSH_KEY)]  ? $env(SSH_KEY)  : ""}]
set auth_type [expr {[info exists env(SSH_TYPE)] ? $env(SSH_TYPE) : "pass"}]
set exit_code 0

set ssh_cmd [list ssh -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=30 -o ServerAliveCountMax=2 -o TCPKeepAlive=yes]
if {$auth_type eq "key" && $key ne ""} {
    lappend ssh_cmd -i $key
}
lappend ssh_cmd -p $port "${user}@${host}"

spawn {*}$ssh_cmd
expect {
    "*password:*" {
        send -- "${pass}\r"
        expect {
            "*password:*" { puts "密码错误"; set exit_code 2 }
            "*Permission denied*" { puts "认证失败"; set exit_code 2 }
            "*Last login*" { }
            timeout { puts "登录后超时"; set exit_code 1 }
        }
    }
    "*passphrase*" {
        send -- "${pass}\r"
        expect {
            "*passphrase*" { puts "密钥短语错误"; set exit_code 2 }
            "*Permission denied*" { puts "认证失败"; set exit_code 2 }
            "*Last login*" { }
            timeout { puts "登录后超时"; set exit_code 1 }
        }
    }
    "*yes/no*" { send "yes\r"; exp_continue }
    "*Connection refused*" { puts "连接被拒绝"; set exit_code 3 }
    "*No route to host*" { puts "主机不可达"; set exit_code 4 }
    "*Connection timed out*" { puts "连接超时"; set exit_code 1 }
    "*Host key verification failed*" { puts "主机密钥验证失败"; set exit_code 5 }
    "*Could not resolve hostname*" { puts "无法解析主机名"; set exit_code 6 }
    timeout { puts "连接超时"; set exit_code 1 }
    eof { catch wait result; set exit_code [lindex $result 3] }
}
if {$exit_code == 0} {
    interact
    catch wait result; set exit_code [lindex $result 3]
}
exit $exit_code
