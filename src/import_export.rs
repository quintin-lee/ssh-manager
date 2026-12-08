use crate::config::model::{AuthType, ConfigFile, Node};
use crate::error::AppError;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::collections::HashSet;

#[derive(Default)]
struct PendingHost {
    name: String,
    host: String,
    port: Option<u16>,
    user: Option<String>,
    keypath: Option<String>,
    jump: Option<Option<String>>,
    in_wildcard: bool,
}

#[derive(Default)]
struct WildcardDefaults {
    port: Option<u16>,
    user: Option<String>,
    keypath: Option<String>,
    jump: Option<String>,
}

fn strip_ssh_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or("").trim()
}

fn unquote_ssh_val(val: &str) -> &str {
    val.trim().trim_matches('"')
}

pub fn import_ssh_config_str(ssh_cfg: &str, existing: &ConfigFile) -> (Vec<Node>, usize) {
    let mut existing_names: HashSet<String> =
        existing.nodes.iter().map(|n| n.name.clone()).collect();
    let mut imported = Vec::new();
    let mut skipped = 0usize;

    let mut defaults = WildcardDefaults::default();
    let mut cur = PendingHost::default();

    let flush = |cur: &mut PendingHost,
                 defaults: &WildcardDefaults,
                 existing_names: &mut HashSet<String>,
                 imported: &mut Vec<Node>,
                 skipped: &mut usize| {
        if cur.in_wildcard {
            *cur = PendingHost::default();
            return;
        }
        if !cur.name.is_empty()
            && !cur.name.contains('*')
            && !cur.name.contains('?')
            && !cur.host.is_empty()
        {
            if existing_names.contains(&cur.name) {
                *skipped += 1;
            } else {
                let port = cur.port.or(defaults.port).unwrap_or(22);
                let port = if port == 0 { 22 } else { port };
                let user = cur
                    .user
                    .clone()
                    .or_else(|| defaults.user.clone())
                    .unwrap_or_else(|| "root".to_string());
                let keypath = cur
                    .keypath
                    .clone()
                    .or_else(|| defaults.keypath.clone())
                    .unwrap_or_default();
                let auth_type = if keypath.is_empty() {
                    AuthType::Pass
                } else {
                    AuthType::Key
                };
                let jump = match cur.jump.take() {
                    Some(explicit) => explicit,
                    None => defaults.jump.clone(),
                };

                existing_names.insert(cur.name.clone());
                imported.push(Node {
                    name: cur.name.clone(),
                    group: "Imported".to_string(),
                    host: cur.host.clone(),
                    port,
                    user,
                    auth_type,
                    pass: String::new(),
                    keypath,
                    tags: String::new(),
                    jump,
                    probe: None,
                });
            }
        }
        *cur = PendingHost::default();
    };

    for raw_line in ssh_cfg.lines() {
        let line = strip_ssh_comment(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let kw = parts.next().unwrap_or("").to_ascii_lowercase();
        let val = parts.next().unwrap_or("").trim();
        if val.is_empty() {
            continue;
        }

        match kw.as_str() {
            "host" => {
                flush(
                    &mut cur,
                    &defaults,
                    &mut existing_names,
                    &mut imported,
                    &mut skipped,
                );
                let host_alias = val.split_whitespace().next().unwrap_or("");
                cur.name = host_alias.to_string();
                cur.in_wildcard = host_alias == "*";
            }
            "hostname" => {
                if !cur.in_wildcard {
                    cur.host = val.to_string();
                }
            }
            "port" => {
                if let Ok(p) = val.parse::<u16>() {
                    if p > 0 {
                        if cur.in_wildcard {
                            defaults.port = Some(p);
                        } else {
                            cur.port = Some(p);
                        }
                    }
                }
            }
            "user" => {
                if cur.in_wildcard {
                    defaults.user = Some(val.to_string());
                } else {
                    cur.user = Some(val.to_string());
                }
            }
            "identityfile" => {
                let cleaned = unquote_ssh_val(val).to_string();
                if cur.in_wildcard {
                    if defaults.keypath.is_none() {
                        defaults.keypath = Some(cleaned);
                    }
                } else if cur.keypath.is_none() {
                    cur.keypath = Some(cleaned);
                }
            }
            "proxyjump" => {
                let cleaned = unquote_ssh_val(val);
                let parsed = if cleaned.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(cleaned.to_string())
                };
                if cur.in_wildcard {
                    defaults.jump = parsed;
                } else {
                    cur.jump = Some(parsed);
                }
            }
            _ => {}
        }
    }

    flush(
        &mut cur,
        &defaults,
        &mut existing_names,
        &mut imported,
        &mut skipped,
    );

    (imported, skipped)
}

pub fn export_ssh_config_str(cfg: &ConfigFile) -> String {
    let mut out = String::from("# Generated by ssh-manager\n");
    for node in &cfg.nodes {
        out.push('\n');
        out.push_str(&format!("Host {}\n", node.name));
        out.push_str(&format!("    HostName {}\n", node.host));
        out.push_str(&format!("    Port {}\n", node.port));
        if !node.user.is_empty() {
            out.push_str(&format!("    User {}\n", node.user));
        }
        if node.auth_type == AuthType::Key && !node.keypath.is_empty() {
            out.push_str(&format!("    IdentityFile {}\n", node.keypath));
        }
        if let Some(jump) = node.jump.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("    ProxyJump {}\n", jump.trim()));
        }
        if !node.group.is_empty() && node.group != "Default" {
            out.push_str(&format!("    # Group: {}\n", node.group));
        }
    }
    out
}

pub fn encode_config_base64(raw: &str) -> String {
    STANDARD.encode(raw.as_bytes())
}

pub fn decode_config_base64(input: &str) -> Result<String, AppError> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(AppError::Message("输入为空，导入失败".to_string()));
    }
    let bytes = STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|_| AppError::Message("无效的 BASE64 格式".to_string()))?;
    String::from_utf8(bytes)
        .map_err(|_| AppError::Message("解码内容不是有效的 UTF-8 文本".to_string()))
}
