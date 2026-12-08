pub mod auth;
pub mod client;
pub mod jump;
pub mod pty;

use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::jump::connect_session_chain;
use crate::ssh::pty::run_interactive_session;
use russh::client as russh_client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub use auth::{InteractionPrompt, TtyPrompter};
pub use pty::SessionIo;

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

pub async fn connect_node_with_options(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    io: SessionIo,
    opts: ConnectOptions,
) -> Result<i32, AppError> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let mut russh_cfg = russh_client::Config::default();
    russh_cfg.keepalive_interval = opts.keepalive_interval;
    russh_cfg.keepalive_max = opts.keepalive_max;
    russh_cfg.inactivity_timeout = None;
    let russh_cfg = Arc::new(russh_cfg);

    let chain = connect_session_chain(
        cfg,
        node,
        known_hosts_path,
        &home,
        prompter,
        russh_cfg,
        opts.connect_timeout,
    )
    .await?;

    let channel = chain.target_handle.channel_open_session().await?;
    let code = run_interactive_session(channel, io).await?;
    let _ = chain
        .target_handle
        .disconnect(russh::Disconnect::ByApplication, "", "en")
        .await;
    Ok(code)
}
