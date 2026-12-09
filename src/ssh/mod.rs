pub mod auth;
pub mod client;
pub mod jump;
pub mod pty;

use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::jump::{connect_session_chain, ConnectedChain};
use crate::ssh::pty::{run_exec_session, run_interactive_session};
use russh::client as russh_client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub use auth::{InteractionPrompt, TtyPrompter};
pub use pty::{ExecIo, SessionIo};

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub connect_timeout: Duration,
    pub keepalive_interval: Option<Duration>,
    pub keepalive_max: usize,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 2,
        }
    }
}

pub fn default_known_hosts_path(home: &Path) -> PathBuf {
    home.join(".ssh").join("known_hosts")
}

pub async fn connect_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
) -> Result<i32, AppError> {
    connect_node_with_options(
        cfg,
        node,
        known_hosts_path,
        prompter,
        SessionIo::Stdio,
        ConnectOptions::default(),
    )
    .await
}

/// 仅建立 SSH 连接并完成认证，不进入交互式会话。
/// 适合在 TUI 中后台调用，连接成功后再决定是否打开标签页或全屏会话。
pub async fn establish_connection(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    home: &Path,
    prompter: &dyn InteractionPrompt,
    opts: ConnectOptions,
) -> Result<ConnectedChain, AppError> {
    let russh_cfg = Arc::new(russh_client::Config {
        keepalive_interval: opts.keepalive_interval,
        keepalive_max: opts.keepalive_max,
        inactivity_timeout: None,
        ..Default::default()
    });

    connect_session_chain(
        cfg,
        node,
        known_hosts_path,
        home,
        prompter,
        russh_cfg,
        opts.connect_timeout,
    )
    .await
}

async fn connect_target_chain(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    opts: ConnectOptions,
) -> Result<ConnectedChain, AppError> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    establish_connection(cfg, node, known_hosts_path, &home, prompter, opts).await
}

pub async fn connect_node_with_options(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    io: SessionIo,
    opts: ConnectOptions,
) -> Result<i32, AppError> {
    let chain = connect_target_chain(cfg, node, known_hosts_path, prompter, opts).await?;
    let channel = chain.target_handle.channel_open_session().await?;
    let code = run_interactive_session(channel, io).await?;
    let _ = chain
        .target_handle
        .disconnect(russh::Disconnect::ByApplication, "", "en")
        .await;
    Ok(code)
}

/// Execute a single non-PTY remote command using standard stdio streams.
pub async fn exec_node_command(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    command: &str,
) -> Result<i32, AppError> {
    exec_node_command_with_options(
        cfg,
        node,
        known_hosts_path,
        prompter,
        command,
        ExecIo::Stdio,
        ConnectOptions::default(),
    )
    .await
}

/// Execute a single non-PTY remote command with custom I/O streams and timeouts.
pub async fn exec_node_command_with_options(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    command: &str,
    io: ExecIo,
    opts: ConnectOptions,
) -> Result<i32, AppError> {
    let chain = connect_target_chain(cfg, node, known_hosts_path, prompter, opts).await?;
    let channel = chain.target_handle.channel_open_session().await?;
    let code = run_exec_session(channel, command, io).await?;
    let _ = chain
        .target_handle
        .disconnect(russh::Disconnect::ByApplication, "", "en")
        .await;
    Ok(code)
}
