use crate::config::model::{AuthType, ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::auth::{
    authenticate_keyboard_interactive_only, authenticate_session, AuthOutcome, AuthTarget,
    InteractionPrompt,
};
use crate::ssh::client::{HostKeyConfirmRequest, SshClientHandler};
use crate::ssh::forward::{new_remote_forward_registry, RemoteForwardRegistry};
use crate::t;
use russh::client::{self, Handle};
use std::collections::HashSet;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JumpSpec {
    NodeRef(String),
    Inline {
        user: Option<String>,
        host: String,
        port: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth_type: AuthType,
    pub pass: String,
    pub keypath: String,
    pub node_name: Option<String>,
}

fn parse_port(raw: &str) -> Result<u16, AppError> {
    let port: u16 = raw
        .parse()
        .map_err(|_| AppError::JumpConfig(t!("ssh.jump.invalid_port", "raw", raw).to_string()))?;
    if port == 0 {
        return Err(AppError::JumpConfig(
            t!("ssh.jump.port_cannot_be_zero").to_string(),
        ));
    }
    Ok(port)
}

fn parse_inline_target(token: &str) -> Result<JumpSpec, AppError> {
    let (user, host_part) = if let Some((u, rest)) = token.split_once('@') {
        let u = u.trim();
        if u.is_empty() || rest.trim().is_empty() {
            return Err(AppError::JumpConfig(
                t!("ssh.jump.invalid_address", "token", token).to_string(),
            ));
        }
        (Some(u.to_string()), rest.trim())
    } else {
        (None, token)
    };

    if let Some(after_open) = host_part.strip_prefix('[') {
        let (addr, rest) = after_open.split_once(']').ok_or_else(|| {
            AppError::JumpConfig(t!("ssh.jump.invalid_ipv6", "token", token).to_string())
        })?;
        if addr.trim().is_empty() {
            return Err(AppError::JumpConfig(
                t!("ssh.jump.invalid_host", "token", token).to_string(),
            ));
        }
        let port = if rest.is_empty() {
            22
        } else if let Some(p_str) = rest.strip_prefix(':') {
            parse_port(p_str)?
        } else {
            return Err(AppError::JumpConfig(
                t!("ssh.jump.invalid_address", "token", token).to_string(),
            ));
        };
        return Ok(JumpSpec::Inline {
            user,
            host: addr.to_string(),
            port,
        });
    }

    if host_part.parse::<IpAddr>().is_ok() {
        return Ok(JumpSpec::Inline {
            user,
            host: host_part.to_string(),
            port: 22,
        });
    }

    if let Some((host, p_str)) = host_part.split_once(':') {
        let host = host.trim();
        if host.is_empty() {
            return Err(AppError::JumpConfig(
                t!("ssh.jump.invalid_host", "token", token).to_string(),
            ));
        }
        let port = parse_port(p_str.trim())?;
        return Ok(JumpSpec::Inline {
            user,
            host: host.to_string(),
            port,
        });
    }

    Ok(JumpSpec::Inline {
        user,
        host: host_part.to_string(),
        port: 22,
    })
}

pub fn parse_jump_list(raw: &str) -> Result<Vec<JumpSpec>, AppError> {
    let mut specs = Vec::new();
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err(AppError::JumpConfig(
                t!("ssh.jump.empty_item", "raw", raw).to_string(),
            ));
        }
        let is_inline = token.contains('@')
            || token.contains(':')
            || token.starts_with('[')
            || token.parse::<IpAddr>().is_ok();
        if is_inline {
            specs.push(parse_inline_target(token)?);
        } else {
            specs.push(JumpSpec::NodeRef(token.to_string()));
        }
    }
    Ok(specs)
}

fn find_unique_node_index(cfg: &ConfigFile, name: &str) -> Result<usize, AppError> {
    let matches: Vec<usize> = cfg
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| (n.name == name).then_some(i))
        .collect();
    match matches.len() {
        0 => Err(AppError::JumpConfig(format!(
            "Jump node '{name}' not found"
        ))),
        1 => Ok(matches[0]),
        _ => Err(AppError::JumpConfig(t!(
            "ssh.jump.duplicate_name",
            "name",
            name
        ))),
    }
}

fn expand_node_jumps(
    cfg: &ConfigFile,
    node: &Node,
    default_user: &str,
    visiting: &mut HashSet<usize>,
    out: &mut Vec<ResolvedHop>,
) -> Result<(), AppError> {
    let Some(raw_jump) = node
        .jump
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };

    for spec in parse_jump_list(raw_jump)? {
        match spec {
            JumpSpec::NodeRef(ref_name) => {
                let target_idx = find_unique_node_index(cfg, &ref_name)?;
                if visiting.contains(&target_idx) {
                    return Err(AppError::JumpConfig(t!(
                        "ssh.jump.circular",
                        "ref_name",
                        ref_name
                    )));
                }
                let target = &cfg.nodes[target_idx];
                visiting.insert(target_idx);
                let res = expand_node_jumps(cfg, target, &target.user, visiting, out);
                visiting.remove(&target_idx);
                res?;
                out.push(ResolvedHop {
                    host: target.host.clone(),
                    port: target.port,
                    user: target.user.clone(),
                    auth_type: target.auth_type,
                    pass: target.pass.clone(),
                    keypath: target.keypath.clone(),
                    node_name: Some(target.name.clone()),
                });
            }
            JumpSpec::Inline { user, host, port } => {
                out.push(ResolvedHop {
                    host,
                    port,
                    user: user.unwrap_or_else(|| default_user.to_string()),
                    auth_type: AuthType::Key,
                    pass: String::new(),
                    keypath: String::new(),
                    node_name: None,
                });
            }
        }
    }

    Ok(())
}

pub fn resolve_jump_chain(cfg: &ConfigFile, node: &Node) -> Result<Vec<ResolvedHop>, AppError> {
    let mut visiting = HashSet::new();
    if let Some(start_idx) = cfg
        .nodes
        .iter()
        .position(|n| std::ptr::eq(n, node))
        .or_else(|| cfg.nodes.iter().position(|n| n == node))
    {
        visiting.insert(start_idx);
    }
    let mut hops = Vec::new();
    expand_node_jumps(cfg, node, &node.user, &mut visiting, &mut hops)?;
    Ok(hops)
}

pub fn validate_jump_graph(cfg: &ConfigFile) -> Result<(), AppError> {
    for (idx, node) in cfg.nodes.iter().enumerate() {
        let mut visiting = HashSet::new();
        visiting.insert(idx);
        let mut hops = Vec::new();
        expand_node_jumps(cfg, node, &node.user, &mut visiting, &mut hops)?;
    }
    Ok(())
}

async fn connect_tcp_with_error(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let addrs: Vec<std::net::SocketAddr> =
        match tokio::time::timeout_at(deadline, tokio::net::lookup_host((host, port))).await {
            Ok(Ok(iter)) => iter.collect(),
            Ok(Err(e)) => {
                if host.parse::<IpAddr>().is_err() {
                    return Err(AppError::DnsResolution(format!("{host}: {e}")));
                }
                return Err(AppError::Io(e));
            }
            Err(_) => return Err(AppError::Timeout(format!("{host}:{port}"))),
        };
    if addrs.is_empty() {
        return Err(AppError::DnsResolution(format!(
            "{host}: did not return a valid address"
        )));
    }

    let mut last_err: Option<io::Error> = None;
    for addr in addrs {
        match tokio::time::timeout_at(deadline, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => last_err = Some(err),
            Err(_) => {
                return Err(AppError::Timeout(format!("{host}:{port}")));
            }
        }
    }

    match last_err {
        Some(err) => match err.kind() {
            io::ErrorKind::ConnectionRefused => {
                Err(AppError::ConnectionRefused(format!("{host}:{port}")))
            }
            io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
                Err(AppError::HostUnreachable(format!("{host}:{port}")))
            }
            io::ErrorKind::TimedOut => Err(AppError::Timeout(format!("{host}:{port}"))),
            _ => Err(AppError::Io(err)),
        },
        None => Err(AppError::Timeout(format!("{host}:{port}"))),
    }
}

pub struct ConnectedChain {
    pub target_handle: Handle<SshClientHandler>,
    pub remote_forwards: RemoteForwardRegistry,
    pub _bastion_handles: Vec<Handle<SshClientHandler>>,
}

async fn connect_stream_with_hostkey<S>(
    russh_cfg: Arc<client::Config>,
    stream: S,
    known_hosts_path: &Path,
    target: &AuthTarget,
    prompter: &dyn InteractionPrompt,
    connect_timeout: Duration,
) -> Result<(Handle<SshClientHandler>, RemoteForwardRegistry), AppError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (hk_tx, mut hk_rx) = mpsc::channel::<HostKeyConfirmRequest>(1);
    let remote_forwards = new_remote_forward_registry();
    let handler = SshClientHandler {
        host: target.host.clone(),
        port: target.port,
        known_hosts_path: PathBuf::from(known_hosts_path),
        confirm_tx: Some(hk_tx),
        remote_forwards: Arc::clone(&remote_forwards),
    };

    let mut connect_fut = Box::pin(client::connect_stream(russh_cfg, stream, handler));
    let timer = tokio::time::sleep(connect_timeout);
    tokio::pin!(timer);

    loop {
        tokio::select! {
            res = &mut connect_fut => return res.map(|h| (h, remote_forwards)),
            req_opt = hk_rx.recv() => {
                if let Some(req) = req_opt {
                    let ans = prompter.confirm_host_key(
                        &req.host,
                        req.port,
                        &req.key_type,
                        &req.fingerprint,
                    );
                    let _ = req.reply.send(ans);
                }
            }
            _ = &mut timer => {
                return Err(AppError::Timeout(format!("{}:{}", target.host, target.port)));
            }
        }
    }
}

async fn open_hop_handle(
    prev: Option<&Handle<SshClientHandler>>,
    target: &AuthTarget,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    russh_cfg: Arc<client::Config>,
    connect_timeout: Duration,
) -> Result<(Handle<SshClientHandler>, RemoteForwardRegistry), AppError> {
    if let Some(prev_handle) = prev {
        let channel = tokio::time::timeout(
            connect_timeout,
            prev_handle.channel_open_direct_tcpip(
                target.host.clone(),
                target.port as u32,
                "127.0.0.1",
                0,
            ),
        )
        .await
        .map_err(|_| AppError::Timeout(format!("{}:{}", target.host, target.port)))??;
        let stream = channel.into_stream();
        connect_stream_with_hostkey(
            russh_cfg,
            stream,
            known_hosts_path,
            target,
            prompter,
            connect_timeout,
        )
        .await
    } else {
        let tcp = connect_tcp_with_error(&target.host, target.port, connect_timeout).await?;
        connect_stream_with_hostkey(
            russh_cfg,
            tcp,
            known_hosts_path,
            target,
            prompter,
            connect_timeout,
        )
        .await
    }
}

pub async fn connect_session_chain(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    home: &Path,
    prompter: &dyn InteractionPrompt,
    russh_cfg: Arc<client::Config>,
    connect_timeout: Duration,
) -> Result<ConnectedChain, AppError> {
    let hops = resolve_jump_chain(cfg, node)?;

    let mut targets: Vec<AuthTarget> = hops
        .into_iter()
        .map(|h| AuthTarget {
            host: h.host,
            port: h.port,
            user: h.user,
            auth_type: h.auth_type,
            pass: h.pass,
            keypath: h.keypath,
            allow_password_fallback: h.node_name.is_none(),
        })
        .collect();

    targets.push(AuthTarget {
        host: node.host.clone(),
        port: node.port,
        user: node.user.clone(),
        auth_type: node.auth_type,
        pass: node.pass.clone(),
        keypath: node.keypath.clone(),
        allow_password_fallback: false,
    });

    let mut handles: Vec<Handle<SshClientHandler>> = Vec::with_capacity(targets.len());
    let mut target_remote_forwards = new_remote_forward_registry();

    for target in &targets {
        let (mut handle, mut rf) = open_hop_handle(
            handles.last(),
            target,
            known_hosts_path,
            prompter,
            Arc::clone(&russh_cfg),
            connect_timeout,
        )
        .await?;

        match authenticate_session(&mut handle, target, home, prompter).await? {
            AuthOutcome::Authenticated => {}
            AuthOutcome::NeedsKeyboardInteractive { initial_pass } => {
                // russh 0.49 only tracks CurrentRequest::KeyboardInteractive cleanly when it is
                // the first auth method on a connection; open a fresh handle for KBI/2FA.
                drop(handle);
                (handle, rf) = open_hop_handle(
                    handles.last(),
                    target,
                    known_hosts_path,
                    prompter,
                    Arc::clone(&russh_cfg),
                    connect_timeout,
                )
                .await?;
                authenticate_keyboard_interactive_only(
                    &mut handle,
                    target,
                    &initial_pass,
                    prompter,
                )
                .await?;
            }
        }

        target_remote_forwards = rf;
        handles.push(handle);
    }

    let target_handle = handles.pop().expect("target handle exists");
    Ok(ConnectedChain {
        target_handle,
        remote_forwards: target_remote_forwards,
        _bastion_handles: handles,
    })
}
