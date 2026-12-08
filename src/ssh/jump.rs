use crate::config::model::{AuthType, ConfigFile, Node};
use crate::error::AppError;
use std::collections::HashSet;
use std::net::IpAddr;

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
        .map_err(|_| AppError::JumpConfig(format!("无效跳板端口: '{raw}'")))?;
    if port == 0 {
        return Err(AppError::JumpConfig("跳板端口不能为 0".to_string()));
    }
    Ok(port)
}

fn parse_inline_target(token: &str) -> Result<JumpSpec, AppError> {
    let (user, host_part) = if let Some((u, rest)) = token.split_once('@') {
        let u = u.trim();
        if u.is_empty() || rest.trim().is_empty() {
            return Err(AppError::JumpConfig(format!("无效跳板地址: '{token}'")));
        }
        (Some(u.to_string()), rest.trim())
    } else {
        (None, token)
    };

    if let Some(after_open) = host_part.strip_prefix('[') {
        let (addr, rest) = after_open
            .split_once(']')
            .ok_or_else(|| AppError::JumpConfig(format!("无效 IPv6 跳板地址: '{token}'")))?;
        if addr.trim().is_empty() {
            return Err(AppError::JumpConfig(format!("无效跳板主机: '{token}'")));
        }
        let port = if rest.is_empty() {
            22
        } else if let Some(p_str) = rest.strip_prefix(':') {
            parse_port(p_str)?
        } else {
            return Err(AppError::JumpConfig(format!("无效跳板地址: '{token}'")));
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
            return Err(AppError::JumpConfig(format!("无效跳板主机: '{token}'")));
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
            return Err(AppError::JumpConfig(format!(
                "跳板配置包含空项: '{raw}'"
            )));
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
            "未找到跳板节点 '{name}'"
        ))),
        1 => Ok(matches[0]),
        _ => Err(AppError::JumpConfig(format!(
            "跳板引用 '{name}' 存在多个同名节点，请保持名称唯一"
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
    let Some(raw_jump) = node.jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };

    for spec in parse_jump_list(raw_jump)? {
        match spec {
            JumpSpec::NodeRef(ref_name) => {
                let target_idx = find_unique_node_index(cfg, &ref_name)?;
                if visiting.contains(&target_idx) {
                    return Err(AppError::JumpConfig(format!(
                        "检测到跳板机循环引用: '{ref_name}'"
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
    if let Some(start_idx) = cfg.nodes.iter().position(|n| n == node) {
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
