use crate::error::VERSION;
use clap::{Parser, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(name = "sshm", disable_help_flag = true, disable_version_flag = true)]
pub struct CliArgs {
    #[arg(short = 'h', long = "help")]
    pub help: bool,

    #[arg(short = 'v', long = "version")]
    pub version: bool,

    #[arg(long = "lang", value_name = "LOCALE", default_value = "en-US")]
    pub lang: String,

    #[arg(long = "config", value_name = "PATH")]
    pub config: Option<PathBuf>,

    #[arg(long = "validate")]
    pub validate: bool,

    #[arg(
        long = "import-ssh-config",
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = ""
    )]
    pub import_ssh_config: Option<String>,

    #[arg(long = "export-ssh-config")]
    pub export_ssh_config: bool,

    #[arg(long = "list")]
    pub list: bool,

    #[arg(long = "format", value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,

    #[arg(long = "parallel", default_value_t = 8, value_name = "N")]
    pub parallel: usize,

    #[arg(short = 'L', value_name = "[BIND:]LPORT:RHOST:RPORT")]
    pub local_forwards: Vec<String>,

    #[arg(short = 'D', value_name = "[BIND:]PORT")]
    pub dynamic_forwards: Vec<String>,

    #[arg(short = 'R', value_name = "[BIND:]RPORT:LHOST:LPORT")]
    pub remote_forwards: Vec<String>,

    #[arg(short = 'N')]
    pub no_shell: bool,

    #[arg(long = "put", num_args = 2, value_names = ["LOCAL", "REMOTE"], conflicts_with = "get")]
    pub put: Option<Vec<String>>,

    #[arg(long = "get", num_args = 2, value_names = ["REMOTE", "LOCAL"], conflicts_with = "put")]
    pub get: Option<Vec<String>>,

    #[arg(short = 'r', long = "recursive")]
    pub recursive: bool,

    #[arg(long = "sftp", conflicts_with_all = ["put", "get", "no_shell"])]
    pub sftp: bool,

    #[arg(value_name = "KEYWORD")]
    pub keyword: Option<String>,

    #[arg(
        value_name = "COMMAND",
        trailing_var_arg = true,
        allow_hyphen_values = true,
        num_args = 0..
    )]
    pub command: Vec<String>,
}

pub fn print_help() {
    println!(
        "\
SSH Manager v{VERSION} - SSH connection management tool

Usage:
  sshm [keyword]        Search & connect directly
  sshm <keyword> -- cmd Execute command on 1 match or in parallel (#tag/@group)
  sshm                  Interactive mode (arrow keys, real-time filter)

Options:
  --help, -h            Show this help message
  --version, -v         Show version information
  --config <path>       Use specified config file
  --validate            Validate config file syntax
  --import-ssh-config f Import Host entries from SSH config
  --export-ssh-config   Export nodes to SSH config format
  --list                List nodes (use --format json for machine-readable output)
  --format <fmt>        Output format: text (default), json
  --parallel <n>        Max concurrent SSH exec tasks (default: 8)
  -L [bind:]lp:host:hp  Forward local port over SSH tunnel
  -D [bind:]port        Start local SOCKS5 dynamic proxy over SSH
  -R [bind:]rp:lhost:lp Forward remote port back to local host over SSH tunnel
  -N                    Do not start remote shell/command (for tunnels)
  --put <local> <rem>   Upload file/dir via SFTP (supports #tag/@group parallel & -r)
  --get <rem> <local>   Download file/dir via SFTP (add -r for recursive dir)
  -r, --recursive       Recursively transfer directories for --put / --get
  --sftp                Start interactive SFTP shell on the matched node
  sshm                  Interactive TUI mode (press F11 / Alt+F for dual-pane SFTP)

Interactive keys:
  ↑↓ / jk / Home End    Navigate     Enter / Shift+↵ Focus or New Tab
  o / F4 / 1-9          PTY / Quick  / or Ctrl+F     Search (#tag / @group)
  Ctrl+P / Alt+K        Command Palette
  Tab / [ ]             Cycle group  ← → / Space     Fold / Expand group
  \\ / F2 / Ctrl+B       Sidebar ↔ Terminal   < > 0 / Alt+-= Resize sidebar width
  Alt+1-9 / Alt+←→      Switch Tab   F3 / Alt+P / X  Split / Switch / Swap pane
  Alt+R                 Reconnect    Alt+T             Tunnel Manager (L/D/R)
  F6 / Alt+B            Broadcast    F9 / Alt+S      Snippets (/ search, a add)
  F7 Alt+/ / F8 Alt+V   Term Search / Copy Mode      Alt+M Toggle mouse capture
  F11 / Alt+F           Dual-pane SFTP (u/F5/R/S transfer/sync, e edit, X cancel)
  Ctrl+W / Alt+0        Close Tab / Details          ESC / Ctrl+C Clear/Cancel
  a Add    e Edit       c Clone      d Delete        u Undo (Form: Ctrl+T pass)
  p Preview  s Sort     F5 Refresh   r Recent        t Theme
  x Export   i Import   h Help       q Quit

Environment:
  SSH_MANAGER_CONFIG    Path to config file
  SSHM_KEEPALIVE_SECS   Default SSH keepalive interval seconds (0 disables)
  SSHM_SCROLLBACK       Max embedded terminal scrollback lines (default: 5000)"
    );
}
