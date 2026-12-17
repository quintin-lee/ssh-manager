pub mod auth;
pub mod client;
pub mod forward;
pub mod jump;
pub mod pty;
pub mod sftp;
pub mod sftp_shell;
pub mod transfer;

use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::jump::{connect_session_chain, ConnectedChain};
use crate::ssh::pty::{run_exec_session, run_interactive_session};
use crate::t;
use russh::client as russh_client;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::AsyncWrite;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub use auth::{InteractionPrompt, TtyPrompter};
pub use forward::{
    parse_dynamic_forward, parse_local_forward, parse_remote_forward, parse_tunnel_rule,
    start_forwards, start_remote_forward, start_single_dynamic_forward_rw,
    start_single_local_forward_rw, stop_remote_forward, DynamicForwardSpec, ForwardConfig,
    LocalForwardSpec, RemoteForwardRegistry, RemoteForwardSpec, RemoteTunnelHandle, TunnelHandle,
    TunnelRule,
};
pub use pty::{ExecIo, SessionIo};
pub use sftp::{
    format_byte_size, format_permissions, partial_download_path, remote_basename, remote_join,
    remote_parent, sanitize_relative_component, NodeTransferOutcome, SftpClient, SftpEntry,
    SyncSummary, TransferOptions, TransferProgress, TransferSummary,
};
pub use sftp_shell::{
    execute_sftp_shell_cmd, parse_sftp_command, run_sftp_shell, SftpShellCmd, SftpShellState,
};
pub use transfer::{
    download_file_from_node, download_path_from_node, shell_single_quote, upload_file_to_node,
    upload_path_to_node, upload_path_to_nodes_parallel,
};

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

impl ConnectOptions {
    /// Resolve connection options for `node`, honoring `node.keepalive_secs`
    /// or `SSHM_KEEPALIVE_SECS` (`0` disables SSH keepalive).
    pub fn for_node(node: &Node) -> Self {
        let mut opts = Self::default();
        let secs = node.keepalive_secs.or_else(|| {
            std::env::var("SSHM_KEEPALIVE_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        });
        if let Some(secs) = secs {
            opts.keepalive_interval = if secs == 0 {
                None
            } else {
                Some(Duration::from_secs(secs))
            };
        }
        opts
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
        ConnectOptions::for_node(node),
    )
    .await
}

/// Establish SSH connection and complete authentication only, without entering interactive session.
/// Suitable for background calls in TUI; decide whether to open tab or full-screen session after connection succeeds.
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

pub enum TunnelSessionMode {
    Interactive(SessionIo),
    Exec { command: String, io: ExecIo },
    NoCommand,
}

/// Connect to a node, optionally open `-L` / `-D` tunnels, run the requested session mode,
/// and return the final process exit code.
pub async fn run_node_with_forwards(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    forwards: &ForwardConfig,
    mode: TunnelSessionMode,
    opts: ConnectOptions,
) -> Result<i32, AppError> {
    let mut chain = connect_target_chain(cfg, node, known_hosts_path, prompter, opts).await?;
    let mut remote_guards = Vec::with_capacity(forwards.remotes.len());
    for spec in &forwards.remotes {
        match start_remote_forward(&mut chain.target_handle, &chain.remote_forwards, spec).await {
            Ok(h) => remote_guards.push(h),
            Err(e) => {
                for rg in remote_guards {
                    stop_remote_forward(
                        &chain.target_handle,
                        &chain.remote_forwards,
                        &rg.bind_addr,
                        rg.bound_port,
                    )
                    .await;
                }
                return Err(e);
            }
        }
    }

    let target_handle = Arc::new(chain.target_handle);
    let remote_registry = chain.remote_forwards;
    let _bastion_handles = chain._bastion_handles;

    let _tunnels = if forwards.locals.is_empty() && forwards.dynamics.is_empty() {
        Vec::new()
    } else {
        match start_forwards(
            Arc::clone(&target_handle),
            &forwards.locals,
            &forwards.dynamics,
        )
        .await
        {
            Ok(tunnels) => tunnels,
            Err(err) => {
                for rg in &remote_guards {
                    stop_remote_forward(
                        &target_handle,
                        &remote_registry,
                        &rg.bind_addr,
                        rg.bound_port,
                    )
                    .await;
                }
                let _ = target_handle
                    .disconnect(russh::Disconnect::ByApplication, "", "en")
                    .await;
                return Err(err);
            }
        }
    };

    if matches!(mode, TunnelSessionMode::NoCommand) && (!forwards.is_empty()) {
        for t in &_tunnels {
            eprintln!(
                "{}",
                t!(
                    "ssh.tunnel.listening",
                    "local_addr",
                    &t.local_addr.to_string()
                )
            );
        }
        for rg in &remote_guards {
            eprintln!(
                "{}",
                t!(
                    "ssh.tunnel.remote_listening",
                    "addr",
                    &rg.bind_addr.to_string(),
                    "port",
                    &rg.bound_port.to_string()
                )
            );
        }
    }

    let code = match mode {
        TunnelSessionMode::Interactive(io) => {
            let channel = target_handle.channel_open_session().await?;
            run_interactive_session(channel, io).await?
        }
        TunnelSessionMode::Exec { command, io } => {
            let channel = target_handle.channel_open_session().await?;
            run_exec_session(channel, &command, io).await?
        }
        TunnelSessionMode::NoCommand => {
            wait_for_tunnel_interrupt().await?;
            0
        }
    };

    drop(_tunnels);
    for rg in remote_guards {
        stop_remote_forward(
            &target_handle,
            &remote_registry,
            &rg.bind_addr,
            rg.bound_port,
        )
        .await;
    }
    let _ = target_handle
        .disconnect(russh::Disconnect::ByApplication, "", "en")
        .await;
    Ok(code)
}

async fn wait_for_tunnel_interrupt() -> Result<(), AppError> {
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
        _ = sighup.recv() => {}
    }
    Ok(())
}

pub async fn connect_node_with_options(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    io: SessionIo,
    opts: ConnectOptions,
) -> Result<i32, AppError> {
    run_node_with_forwards(
        cfg,
        node,
        known_hosts_path,
        prompter,
        &ForwardConfig::default(),
        TunnelSessionMode::Interactive(io),
        opts,
    )
    .await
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
        ConnectOptions::for_node(node),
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
    run_node_with_forwards(
        cfg,
        node,
        known_hosts_path,
        prompter,
        &ForwardConfig::default(),
        TunnelSessionMode::Exec {
            command: command.to_string(),
            io,
        },
        opts,
    )
    .await
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeExecOutcome {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub error: Option<String>,
}

pub(crate) const MAX_CAPTURED_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub(crate) struct SharedBufferWriter(pub(crate) Arc<Mutex<Vec<u8>>>);

impl AsyncWrite for SharedBufferWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let remaining = MAX_CAPTURED_OUTPUT_BYTES.saturating_sub(guard.len());
        let take = remaining.min(buf.len());
        guard.extend_from_slice(&buf[..take]);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

pub(crate) fn captured_output_string(buf: &Arc<Mutex<Vec<u8>>>) -> String {
    let guard = buf.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::from_utf8_lossy(&guard).into_owned();
    if guard.len() >= MAX_CAPTURED_OUTPUT_BYTES {
        text.push_str("\n...[output truncated]");
    }
    text
}

pub(crate) struct SerializedPrompter {
    pub(crate) inner: Arc<dyn InteractionPrompt>,
    pub(crate) lock: Mutex<()>,
}

impl InteractionPrompt for SerializedPrompter {
    fn prompt_secret(&self, prompt: &str) -> Result<String, AppError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.prompt_secret(prompt)
    }

    fn prompt_text(&self, prompt: &str) -> Result<String, AppError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.prompt_text(prompt)
    }

    fn confirm_host_key(
        &self,
        host: &str,
        port: u16,
        key_type: &str,
        fingerprint: &str,
    ) -> Result<bool, AppError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.inner
            .confirm_host_key(host, port, key_type, fingerprint)
    }
}

/// Execute a non-PTY remote command concurrently across multiple nodes, bounded by
/// `concurrency` and returning captured results in the original node order.
pub async fn exec_nodes_parallel(
    cfg: &ConfigFile,
    nodes: &[Node],
    known_hosts_path: &Path,
    prompter: Arc<dyn InteractionPrompt>,
    command: &str,
    concurrency: usize,
    opts: ConnectOptions,
) -> Vec<NodeExecOutcome> {
    if nodes.is_empty() {
        return Vec::new();
    }

    let cfg_arc = Arc::new(cfg.clone());
    let kh_arc = Arc::new(known_hosts_path.to_path_buf());
    let cmd_arc = Arc::new(command.to_string());
    let sem = Arc::new(Semaphore::new(concurrency.max(1)));
    let serialized_prompter = Arc::new(SerializedPrompter {
        inner: prompter,
        lock: Mutex::new(()),
    });

    let mut join_set = JoinSet::new();
    for (idx, node) in nodes.iter().cloned().enumerate() {
        let cfg_cloned = Arc::clone(&cfg_arc);
        let kh_cloned = Arc::clone(&kh_arc);
        let cmd_cloned = Arc::clone(&cmd_arc);
        let sem_cloned = Arc::clone(&sem);
        let prompt_cloned = Arc::clone(&serialized_prompter);
        let opts_cloned = opts.clone();

        join_set.spawn(async move {
            let _permit = sem_cloned.acquire_owned().await.ok();
            let out_buf = Arc::new(Mutex::new(Vec::new()));
            let err_buf = Arc::new(Mutex::new(Vec::new()));
            let io = ExecIo::Piped {
                stdin: Box::new(tokio::io::empty()),
                stdout: Box::new(SharedBufferWriter(Arc::clone(&out_buf))),
                stderr: Box::new(SharedBufferWriter(Arc::clone(&err_buf))),
            };

            let res = exec_node_command_with_options(
                &cfg_cloned,
                &node,
                &kh_cloned,
                prompt_cloned.as_ref(),
                &cmd_cloned,
                io,
                opts_cloned,
            )
            .await;

            let stdout = captured_output_string(&out_buf);
            let stderr = captured_output_string(&err_buf);
            let outcome = match res {
                Ok(code) => NodeExecOutcome {
                    name: node.name,
                    host: node.host,
                    port: node.port,
                    exit_code: code,
                    stdout,
                    stderr,
                    error: None,
                },
                Err(err) => NodeExecOutcome {
                    name: node.name,
                    host: node.host,
                    port: node.port,
                    exit_code: err.exit_code(),
                    stdout,
                    stderr,
                    error: Some(err.to_string()),
                },
            };
            (idx, outcome)
        });
    }

    let mut collected = Vec::with_capacity(nodes.len());
    while let Some(joined) = join_set.join_next().await {
        if let Ok(item) = joined {
            collected.push(item);
        }
    }
    collected.sort_by_key(|(idx, _)| *idx);
    collected.into_iter().map(|(_, outcome)| outcome).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn shared_buffer_writer_caps_captured_output() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let mut writer = SharedBufferWriter(Arc::clone(&buf));
        let huge = vec![b'x'; MAX_CAPTURED_OUTPUT_BYTES + 1024 * 1024];
        writer.write_all(&huge).await.unwrap();
        assert_eq!(buf.lock().unwrap().len(), MAX_CAPTURED_OUTPUT_BYTES);
        let captured = captured_output_string(&buf);
        assert!(captured.ends_with("[output truncated]"));
    }
}
