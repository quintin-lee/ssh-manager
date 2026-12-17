use crate::error::AppError;
use crate::ssh::client::SshClientHandler;
use crate::t;
use russh::client::Handle;
use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

pub type RemoteForwardRegistry = Arc<Mutex<HashMap<(String, u16), (String, u16)>>>;

pub fn new_remote_forward_registry() -> RemoteForwardRegistry {
    Arc::new(Mutex::new(HashMap::new()))
}

pub fn lookup_remote_forward(
    registry: &RemoteForwardRegistry,
    addr: &str,
    port: u16,
) -> Option<(String, u16)> {
    let guard = registry.lock().ok()?;
    guard.get(&(addr.to_string(), port)).cloned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalForwardSpec {
    pub bind_addr: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicForwardSpec {
    pub bind_addr: String,
    pub bind_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteForwardSpec {
    pub bind_addr: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelRule {
    Local(LocalForwardSpec),
    Dynamic(DynamicForwardSpec),
    Remote(RemoteForwardSpec),
}

impl TunnelRule {
    pub fn to_config_string(&self) -> String {
        match self {
            Self::Local(s) => {
                format!(
                    "L:{}:{}:{}:{}",
                    s.bind_addr, s.bind_port, s.target_host, s.target_port
                )
            }
            Self::Dynamic(s) => format!("D:{}:{}", s.bind_addr, s.bind_port),
            Self::Remote(s) => {
                format!(
                    "R:{}:{}:{}:{}",
                    s.bind_addr, s.bind_port, s.target_host, s.target_port
                )
            }
        }
    }

    pub fn describe(&self) -> (String, String, String) {
        match self {
            Self::Local(s) => (
                t!("ssh.forward.local").to_string(),
                format!("{}:{}", s.bind_addr, s.bind_port),
                format!("{}:{}", s.target_host, s.target_port),
            ),
            Self::Dynamic(s) => (
                "D SOCKS5".to_string(),
                format!("{}:{}", s.bind_addr, s.bind_port),
                t!("ssh.forward.dynamic").to_string(),
            ),
            Self::Remote(s) => (
                t!("ssh.forward.remote").to_string(),
                format!("{}:{}", s.bind_addr, s.bind_port),
                format!("{}:{}", s.target_host, s.target_port),
            ),
        }
    }
}

pub fn parse_tunnel_rule(raw: &str) -> Result<TunnelRule, AppError> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("-L")
        .or_else(|| trimmed.strip_prefix("L:"))
        .or_else(|| trimmed.strip_prefix("l:"))
    {
        return Ok(TunnelRule::Local(parse_local_forward(rest.trim())?));
    }
    if let Some(rest) = trimmed
        .strip_prefix("-D")
        .or_else(|| trimmed.strip_prefix("D:"))
        .or_else(|| trimmed.strip_prefix("d:"))
    {
        return Ok(TunnelRule::Dynamic(parse_dynamic_forward(rest.trim())?));
    }
    if let Some(rest) = trimmed
        .strip_prefix("-R")
        .or_else(|| trimmed.strip_prefix("R:"))
        .or_else(|| trimmed.strip_prefix("r:"))
    {
        return Ok(TunnelRule::Remote(parse_remote_forward(rest.trim())?));
    }
    Err(AppError::JumpConfig(t!(
        "ssh.forward.invalid_tunnel_rule",
        "raw",
        raw
    )))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForwardConfig {
    pub locals: Vec<LocalForwardSpec>,
    pub dynamics: Vec<DynamicForwardSpec>,
    pub remotes: Vec<RemoteForwardSpec>,
}

impl ForwardConfig {
    pub fn is_empty(&self) -> bool {
        self.locals.is_empty() && self.dynamics.is_empty() && self.remotes.is_empty()
    }
}

pub struct RemoteTunnelHandle {
    pub bind_addr: String,
    pub bound_port: u16,
}

pub struct TunnelHandle {
    pub local_addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn split_bracket_colons(raw: &str) -> Result<Vec<String>, AppError> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_brackets = false;
    let mut chars = raw.trim().chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '[' if !in_brackets && cur.is_empty() => {
                in_brackets = true;
            }
            ']' if in_brackets => {
                in_brackets = false;
                if matches!(chars.peek(), Some(&c) if c != ':') {
                    return Err(AppError::JumpConfig(format!(
                        "Invalid forward syntax: '{raw}'"
                    )));
                }
            }
            ':' if !in_brackets => {
                parts.push(cur.clone());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if in_brackets {
        return Err(AppError::JumpConfig(format!(
            "Unclosed IPv6 brackets: '{raw}'"
        )));
    }
    parts.push(cur);
    Ok(parts)
}

fn parse_port_str(raw: &str, allow_zero: bool, label: &str) -> Result<u16, AppError> {
    let port: u16 = raw
        .trim()
        .parse()
        .map_err(|_| AppError::JumpConfig(format!("Invalid {label} port: '{raw}'")))?;
    if !allow_zero && port == 0 {
        return Err(AppError::JumpConfig(format!("{label} port cannot be 0")));
    }
    Ok(port)
}

/// Parse `-L` local forward specification:
/// `[bind_address:]port:host:hostport` (supporting IPv6 `[::1]` brackets).
pub fn parse_local_forward(raw: &str) -> Result<LocalForwardSpec, AppError> {
    let parts = split_bracket_colons(raw)?;
    let (bind_addr, bind_port_str, target_host, target_port_str) = match parts.as_slice() {
        [lp, th, tp] => (
            "127.0.0.1".to_string(),
            lp.as_str(),
            th.as_str(),
            tp.as_str(),
        ),
        [ba, lp, th, tp] => {
            let bind = if ba.trim().is_empty() {
                "127.0.0.1".to_string()
            } else {
                ba.trim().to_string()
            };
            (bind, lp.as_str(), th.as_str(), tp.as_str())
        }
        _ => {
            return Err(AppError::JumpConfig(t!(
                "ssh.forward.invalid_local",
                "raw",
                raw
            )));
        }
    };

    let target_host = target_host.trim();
    if target_host.is_empty() {
        return Err(AppError::JumpConfig(t!(
            "ssh.forward.local_missing_target",
            "raw",
            raw
        )));
    }
    let bind_port = parse_port_str(bind_port_str, true, &t!("ssh.forward.local_listen"))?;
    let target_port = parse_port_str(target_port_str, false, &t!("ssh.forward.remote_target"))?;

    Ok(LocalForwardSpec {
        bind_addr,
        bind_port,
        target_host: target_host.to_string(),
        target_port,
    })
}

/// Parse `-D` dynamic SOCKS5 specification: `[bind_address:]port`.
pub fn parse_dynamic_forward(raw: &str) -> Result<DynamicForwardSpec, AppError> {
    let parts = split_bracket_colons(raw)?;
    let (bind_addr, bind_port_str) = match parts.as_slice() {
        [lp] => ("127.0.0.1".to_string(), lp.as_str()),
        [ba, lp] => {
            let bind = if ba.trim().is_empty() {
                "127.0.0.1".to_string()
            } else {
                ba.trim().to_string()
            };
            (bind, lp.as_str())
        }
        _ => {
            return Err(AppError::JumpConfig(t!(
                "ssh.forward.invalid_dynamic",
                "raw",
                raw
            )));
        }
    };
    let bind_port = parse_port_str(bind_port_str, true, &t!("ssh.forward.socks5_listen"))?;
    Ok(DynamicForwardSpec {
        bind_addr,
        bind_port,
    })
}

/// Parse `-R` remote reverse forward specification: `[bind_address:]rport:lhost:lport`.
pub fn parse_remote_forward(raw: &str) -> Result<RemoteForwardSpec, AppError> {
    let parts = split_bracket_colons(raw)?;
    let (bind_addr, bind_port_str, target_host, target_port_str) = match parts.as_slice() {
        [rp, lh, lp] => (
            "127.0.0.1".to_string(),
            rp.as_str(),
            lh.as_str(),
            lp.as_str(),
        ),
        [ba, rp, lh, lp] => {
            let bind = if ba.trim().is_empty() {
                "127.0.0.1".to_string()
            } else {
                ba.trim().to_string()
            };
            (bind, rp.as_str(), lh.as_str(), lp.as_str())
        }
        _ => {
            return Err(AppError::JumpConfig(t!(
                "ssh.forward.invalid_remote",
                "raw",
                raw
            )));
        }
    };

    let target_host = target_host.trim();
    if target_host.is_empty() {
        return Err(AppError::JumpConfig(t!(
            "ssh.forward.remote_missing_target",
            "raw",
            raw
        )));
    }
    let bind_port = parse_port_str(bind_port_str, true, &t!("ssh.forward.remote_listen"))?;
    let target_port = parse_port_str(target_port_str, false, &t!("ssh.forward.local_target"))?;

    Ok(RemoteForwardSpec {
        bind_addr,
        bind_port,
        target_host: target_host.to_string(),
        target_port,
    })
}

async fn bind_forward_listener(bind_addr: &str, bind_port: u16) -> Result<TcpListener, AppError> {
    let listener = TcpListener::bind((bind_addr, bind_port))
        .await
        .map_err(|e| {
            AppError::Message(
                t!(
                    "ssh.forward.listen_failed",
                    "bind_addr",
                    bind_addr,
                    "bind_port",
                    &bind_port.to_string(),
                    "e",
                    &e.to_string()
                )
                .to_string(),
            )
        })?;
    Ok(listener)
}

async fn bridge_tcp_to_direct_tcpip(
    handle: &Handle<SshClientHandler>,
    mut tcp: TcpStream,
    target_host: &str,
    target_port: u16,
    peer: SocketAddr,
) {
    let Ok(channel) = handle
        .channel_open_direct_tcpip(
            target_host,
            u32::from(target_port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        )
        .await
    else {
        return;
    };
    let mut ssh_stream = channel.into_stream();
    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ssh_stream).await;
}

async fn read_socks5_target(tcp: &mut TcpStream) -> Option<(String, u16)> {
    let mut ver_nmethods = [0u8; 2];
    if tcp.read_exact(&mut ver_nmethods).await.is_err() || ver_nmethods[0] != 0x05 {
        return None;
    }
    let nmethods = usize::from(ver_nmethods[1]);
    let mut methods = vec![0u8; nmethods];
    if tcp.read_exact(&mut methods).await.is_err() {
        return None;
    }
    if !methods.contains(&0x00) {
        let _ = tcp.write_all(&[0x05, 0xFF]).await;
        return None;
    }
    if tcp.write_all(&[0x05, 0x00]).await.is_err() {
        return None;
    }

    let mut req_head = [0u8; 4];
    if tcp.read_exact(&mut req_head).await.is_err() || req_head[0] != 0x05 {
        return None;
    }
    let cmd = req_head[1];
    let atyp = req_head[3];

    let target_host = match atyp {
        0x01 => {
            let mut ip = [0u8; 4];
            if tcp.read_exact(&mut ip).await.is_err() {
                return None;
            }
            Ipv4Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len_buf = [0u8; 1];
            if tcp.read_exact(&mut len_buf).await.is_err() {
                return None;
            }
            let mut domain = vec![0u8; usize::from(len_buf[0])];
            if tcp.read_exact(&mut domain).await.is_err() {
                return None;
            }
            let Ok(s) = String::from_utf8(domain) else {
                let _ = tcp
                    .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
                return None;
            };
            s
        }
        0x04 => {
            let mut ip = [0u8; 16];
            if tcp.read_exact(&mut ip).await.is_err() {
                return None;
            }
            Ipv6Addr::from(ip).to_string()
        }
        _ => {
            let _ = tcp
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return None;
        }
    };

    let mut port_buf = [0u8; 2];
    if tcp.read_exact(&mut port_buf).await.is_err() {
        return None;
    }
    let target_port = u16::from_be_bytes(port_buf);

    if cmd != 0x01 {
        let _ = tcp
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return None;
    }
    Some((target_host, target_port))
}

async fn reply_socks5_channel(
    mut tcp: TcpStream,
    channel: Result<russh::Channel<russh::client::Msg>, russh::Error>,
) {
    match channel {
        Ok(channel) => {
            if tcp
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .is_err()
            {
                return;
            }
            let mut ssh_stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ssh_stream).await;
        }
        Err(_) => {
            let _ = tcp
                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
        }
    }
}

async fn handle_socks5_client(
    handle: Arc<Handle<SshClientHandler>>,
    mut tcp: TcpStream,
    peer: SocketAddr,
) {
    let Some((target_host, target_port)) = read_socks5_target(&mut tcp).await else {
        return;
    };
    let res = handle
        .channel_open_direct_tcpip(
            target_host,
            u32::from(target_port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        )
        .await;
    reply_socks5_channel(tcp, res).await;
}

/// Start a `-R` reverse forward on an active SSH handle and record its mapping in `registry`.
pub async fn start_remote_forward(
    handle: &mut Handle<SshClientHandler>,
    registry: &RemoteForwardRegistry,
    spec: &RemoteForwardSpec,
) -> Result<RemoteTunnelHandle, AppError> {
    let key_pre = (spec.bind_addr.clone(), spec.bind_port);
    if spec.bind_port > 0 {
        if let Ok(mut guard) = registry.lock() {
            guard.insert(
                key_pre.clone(),
                (spec.target_host.clone(), spec.target_port),
            );
        }
    }

    let returned = match handle
        .tcpip_forward(spec.bind_addr.clone(), u32::from(spec.bind_port))
        .await
    {
        Ok(p) => p,
        Err(e) => {
            if spec.bind_port > 0 {
                if let Ok(mut guard) = registry.lock() {
                    guard.remove(&key_pre);
                }
            }
            return Err(AppError::Message(
                t!(
                    "ssh.forward.remote_failed",
                    "rport",
                    &spec.bind_port.to_string(),
                    "lhost",
                    &spec.bind_addr.to_string(),
                    "lport",
                    &spec.bind_port.to_string(),
                    "e",
                    &e.to_string()
                )
                .to_string(),
            ));
        }
    };

    let bound_port = if spec.bind_port == 0 {
        match u16::try_from(returned) {
            Ok(port) => port,
            Err(_) => {
                let _ = handle
                    .cancel_tcpip_forward(spec.bind_addr.clone(), returned)
                    .await;
                return Err(AppError::Message(
                    t!(
                        "ssh.forward.invalid_port",
                        "returned",
                        &returned.to_string()
                    )
                    .to_string(),
                ));
            }
        }
    } else {
        spec.bind_port
    };
    if let Ok(mut guard) = registry.lock() {
        guard.insert(
            (spec.bind_addr.clone(), bound_port),
            (spec.target_host.clone(), spec.target_port),
        );
    }

    Ok(RemoteTunnelHandle {
        bind_addr: spec.bind_addr.clone(),
        bound_port,
    })
}

/// Cancel a previously started `-R` reverse forward and remove its routing entry.
pub async fn stop_remote_forward(
    handle: &Handle<SshClientHandler>,
    registry: &RemoteForwardRegistry,
    bind_addr: &str,
    bound_port: u16,
) {
    if let Ok(mut guard) = registry.lock() {
        guard.remove(&(bind_addr.to_string(), bound_port));
    }
    let _ = handle
        .cancel_tcpip_forward(bind_addr.to_string(), u32::from(bound_port))
        .await;
}

/// Start one `-L` forward backed by a `RwLock`-guarded SSH handle (used by live TUI sessions).
pub async fn start_single_local_forward_rw(
    handle: Arc<RwLock<Handle<SshClientHandler>>>,
    spec: &LocalForwardSpec,
) -> Result<TunnelHandle, AppError> {
    let listener = bind_forward_listener(&spec.bind_addr, spec.bind_port).await?;
    let local_addr = listener.local_addr()?;
    let target_host = spec.target_host.clone();
    let target_port = spec.target_port;
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut tcp, peer)) = listener.accept().await else {
                break;
            };
            let h_conn = Arc::clone(&handle);
            let host_conn = target_host.clone();
            tokio::spawn(async move {
                let channel = {
                    let guard = h_conn.read().await;
                    guard
                        .channel_open_direct_tcpip(
                            host_conn,
                            u32::from(target_port),
                            peer.ip().to_string(),
                            u32::from(peer.port()),
                        )
                        .await
                };
                if let Ok(channel) = channel {
                    let mut ssh_stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ssh_stream).await;
                }
            });
        }
    });
    Ok(TunnelHandle { local_addr, task })
}

/// Start one `-D` SOCKS5 forward backed by a `RwLock`-guarded SSH handle (used by live TUI sessions).
pub async fn start_single_dynamic_forward_rw(
    handle: Arc<RwLock<Handle<SshClientHandler>>>,
    spec: &DynamicForwardSpec,
) -> Result<TunnelHandle, AppError> {
    let listener = bind_forward_listener(&spec.bind_addr, spec.bind_port).await?;
    let local_addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut tcp, peer)) = listener.accept().await else {
                break;
            };
            let h_conn = Arc::clone(&handle);
            tokio::spawn(async move {
                let Some((target_host, target_port)) = read_socks5_target(&mut tcp).await else {
                    return;
                };
                let channel = {
                    let guard = h_conn.read().await;
                    guard
                        .channel_open_direct_tcpip(
                            target_host,
                            u32::from(target_port),
                            peer.ip().to_string(),
                            u32::from(peer.port()),
                        )
                        .await
                };
                reply_socks5_channel(tcp, channel).await;
            });
        }
    });
    Ok(TunnelHandle { local_addr, task })
}

/// Bind and start all configured `-L` and `-D` forwards on `handle`.
pub async fn start_forwards(
    handle: Arc<Handle<SshClientHandler>>,
    locals: &[LocalForwardSpec],
    dynamics: &[DynamicForwardSpec],
) -> Result<Vec<TunnelHandle>, AppError> {
    let mut guards = Vec::with_capacity(locals.len() + dynamics.len());

    for spec in locals {
        let listener = bind_forward_listener(&spec.bind_addr, spec.bind_port).await?;
        let local_addr = listener.local_addr()?;
        let target_host = spec.target_host.clone();
        let target_port = spec.target_port;
        let h = Arc::clone(&handle);
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, peer)) = listener.accept().await else {
                    break;
                };
                let h_conn = Arc::clone(&h);
                let host_conn = target_host.clone();
                tokio::spawn(async move {
                    bridge_tcp_to_direct_tcpip(&h_conn, tcp, &host_conn, target_port, peer).await;
                });
            }
        });
        guards.push(TunnelHandle { local_addr, task });
    }

    for spec in dynamics {
        let listener = bind_forward_listener(&spec.bind_addr, spec.bind_port).await?;
        let local_addr = listener.local_addr()?;
        let h = Arc::clone(&handle);
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, peer)) = listener.accept().await else {
                    break;
                };
                let h_conn = Arc::clone(&h);
                tokio::spawn(async move {
                    handle_socks5_client(h_conn, tcp, peer).await;
                });
            }
        });
        guards.push(TunnelHandle { local_addr, task });
    }

    Ok(guards)
}
