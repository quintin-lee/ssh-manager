use crate::error::VERSION;
use crate::t;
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

    #[arg(
        long = "lang",
        value_name = "LOCALE",
        help = "Override UI language (en-US/zh-CN). Falls back to config lang: field, then SSH_MANAGER_LANG, then en-US"
    )]
    pub lang: Option<String>,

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
    let help = t!("cli.help_text").replace("{VERSION}", VERSION);
    println!("{help}");
}
