use crate::error::AppError;
use crate::ssh::client::SshClientHandler;
use russh::client::Handle;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForwardConfig {
    pub locals: Vec<LocalForwardSpec>,
    pub dynamics: Vec<DynamicForwardSpec>,
}

impl ForwardConfig {
    pub fn is_empty(&self) -> bool {
        self.locals.is_empty() && self.dynamics.is_empty()
    }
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
                    return Err(AppError::JumpConfig(format!("无效转发语法: '{raw}'")));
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
        return Err(AppError::JumpConfig(format!("未闭合 IPv6 方括号: '{raw}'")));
    }
    parts.push(cur);
    Ok(parts)
}

fn parse_port_str(raw: &str, allow_zero: bool, label: &str) -> Result<u16, AppError> {
    let port: u16 = raw
        .trim()
        .parse()
        .map_err(|_| AppError::JumpConfig(format!("无效{label}端口: '{raw}'")))?;
    if !allow_zero && port == 0 {
        return Err(AppError::JumpConfig(format!("{label}端口不能为 0")));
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
            return Err(AppError::JumpConfig(format!(
                "无效本地转发参数 '-L {raw}'，格式应为 [bind:]lport:rhost:rport"
            )));
        }
    };

    let target_host = target_host.trim();
    if target_host.is_empty() {
        return Err(AppError::JumpConfig(format!(
            "本地转发 '-L {raw}' 缺少目标主机"
        )));
    }
    let bind_port = parse_port_str(bind_port_str, true, "本地监听")?;
    let target_port = parse_port_str(target_port_str, false, "远程目标")?;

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
            return Err(AppError::JumpConfig(format!(
                "无效动态代理参数 '-D {raw}'，格式应为 [bind:]port"
            )));
        }
    };
    let bind_port = parse_port_str(bind_port_str, true, "SOCKS5 监听")?;
    Ok(DynamicForwardSpec {
        bind_addr,
        bind_port,
    })
}

async fn bind_forward_listener(bind_addr: &str, bind_port: u16) -> Result<TcpListener, AppError> {
    let listener = TcpListener::bind((bind_addr, bind_port))
        .await
        .map_err(|e| {
            AppError::Message(format!("端口转发监听 {bind_addr}:{bind_port} 失败: {e}"))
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

async fn handle_socks5_client(
    handle: Arc<Handle<SshClientHandler>>,
    mut tcp: TcpStream,
    peer: SocketAddr,
) {
    let mut ver_nmethods = [0u8; 2];
    if tcp.read_exact(&mut ver_nmethods).await.is_err() || ver_nmethods[0] != 0x05 {
        return;
    }
    let nmethods = usize::from(ver_nmethods[1]);
    let mut methods = vec![0u8; nmethods];
    if tcp.read_exact(&mut methods).await.is_err() {
        return;
    }
    if tcp.write_all(&[0x05, 0x00]).await.is_err() {
        return;
    }

    let mut req_head = [0u8; 4];
    if tcp.read_exact(&mut req_head).await.is_err() || req_head[0] != 0x05 {
        return;
    }
    let cmd = req_head[1];
    let atyp = req_head[3];

    let target_host = match atyp {
        0x01 => {
            let mut ip = [0u8; 4];
            if tcp.read_exact(&mut ip).await.is_err() {
                return;
            }
            Ipv4Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len_buf = [0u8; 1];
            if tcp.read_exact(&mut len_buf).await.is_err() {
                return;
            }
            let mut domain = vec![0u8; usize::from(len_buf[0])];
            if tcp.read_exact(&mut domain).await.is_err() {
                return;
            }
            let Ok(s) = String::from_utf8(domain) else {
                let _ = tcp
                    .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
                return;
            };
            s
        }
        0x04 => {
            let mut ip = [0u8; 16];
            if tcp.read_exact(&mut ip).await.is_err() {
                return;
            }
            Ipv6Addr::from(ip).to_string()
        }
        _ => {
            let _ = tcp
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return;
        }
    };

    let mut port_buf = [0u8; 2];
    if tcp.read_exact(&mut port_buf).await.is_err() {
        return;
    }
    let target_port = u16::from_be_bytes(port_buf);

    if cmd != 0x01 {
        let _ = tcp
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return;
    }

    match handle
        .channel_open_direct_tcpip(
            target_host,
            u32::from(target_port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        )
        .await
    {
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
