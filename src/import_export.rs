use crate::config::model::{AuthType, ConfigFile, Node};
use crate::config::secret::is_secret_reference;
use crate::config::writer::append_node_preserving_comments;
use crate::error::AppError;
use crate::t;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Default)]
struct PendingHost {
    names: Vec<String>,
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
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '#' {
            return line[..idx].trim();
        }
    }
    line.trim()
}

fn unquote_ssh_val(val: &str) -> &str {
    val.trim().trim_matches('"')
}

fn split_ssh_directive(line: &str) -> Option<(String, &str)> {
    let sep = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let kw = line[..sep].to_ascii_lowercase();
    let val = line[sep..]
        .trim_start_matches(|c: char| c.is_whitespace() || c == '=')
        .trim();
    if kw.is_empty() || val.is_empty() {
        None
    } else {
        Some((kw, val))
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn expand_ssh_tilde(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn expand_include_pattern(pattern_path: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::new()];
    for comp in pattern_path.components() {
        let mut next = Vec::new();
        match comp {
            Component::Prefix(p) => {
                for c in candidates {
                    let mut pb = c;
                    pb.push(p.as_os_str());
                    next.push(pb);
                }
            }
            Component::RootDir => {
                for c in candidates {
                    let mut pb = c;
                    pb.push(Component::RootDir.as_os_str());
                    next.push(pb);
                }
            }
            Component::CurDir => {
                for c in candidates {
                    let mut pb = c;
                    pb.push(".");
                    next.push(pb);
                }
            }
            Component::ParentDir => {
                for c in candidates {
                    let mut pb = c;
                    pb.push("..");
                    next.push(pb);
                }
            }
            Component::Normal(part) => {
                let pat = part.to_string_lossy();
                if pat.contains('*') || pat.contains('?') {
                    for c in &candidates {
                        let search_dir = if c.as_os_str().is_empty() {
                            Path::new(".")
                        } else {
                            c.as_path()
                        };
                        if let Ok(entries) = fs::read_dir(search_dir) {
                            let mut matched: Vec<PathBuf> = entries
                                .flatten()
                                .filter_map(|e| {
                                    let name = e.file_name();
                                    let name_str = name.to_string_lossy();
                                    if wildcard_match(&pat, &name_str) {
                                        Some(e.path())
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            matched.sort();
                            next.extend(matched);
                        }
                    }
                } else {
                    for c in candidates {
                        next.push(c.join(part));
                    }
                }
            }
        }
        candidates = next;
    }
    candidates.retain(|p| p.is_file());
    candidates
}

fn flatten_ssh_config_file(
    path: &Path,
    home: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut String,
) -> Result<(), AppError> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canon) {
        return Ok(());
    }

    let raw = fs::read_to_string(path)?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));

    for raw_line in raw.lines() {
        let stripped = strip_ssh_comment(raw_line);
        if let Some((kw, val)) = split_ssh_directive(stripped) {
            if kw == "include" {
                for token in val.split_whitespace() {
                    let cleaned = unquote_ssh_val(token);
                    if cleaned.is_empty() {
                        continue;
                    }
                    let expanded = expand_ssh_tilde(cleaned, home);
                    let target_pat = if expanded.is_absolute() {
                        expanded
                    } else {
                        base_dir.join(expanded)
                    };
                    for inc_path in expand_include_pattern(&target_pat) {
                        flatten_ssh_config_file(&inc_path, home, visited, out)?;
                    }
                }
                continue;
            }
        }
        out.push_str(raw_line);
        out.push('\n');
    }
    Ok(())
}

/// Import SSH config from a file path, expanding `Include` directives with cycle protection.
pub fn import_ssh_config_from_path(
    path: &Path,
    existing: &ConfigFile,
    home: &Path,
) -> Result<(Vec<Node>, usize), AppError> {
    let mut visited = HashSet::new();
    let mut flattened = String::new();
    flatten_ssh_config_file(path, home, &mut visited, &mut flattened)?;
    Ok(import_ssh_config_str(&flattened, existing))
}

pub fn import_ssh_config_str(ssh_cfg: &str, existing: &ConfigFile) -> (Vec<Node>, usize) {
    let mut existing_names: HashSet<String> =
        existing.nodes.iter().map(|n| n.name.clone()).collect();
    let mut imported = Vec::new();
    let mut skipped = 0usize;

    let mut defaults = WildcardDefaults::default();
    // Directives before the first Host block are global defaults in ssh_config.
    let mut cur = PendingHost {
        in_wildcard: true,
        ..PendingHost::default()
    };

    let flush = |cur: &mut PendingHost,
                 defaults: &WildcardDefaults,
                 existing_names: &mut HashSet<String>,
                 imported: &mut Vec<Node>,
                 skipped: &mut usize| {
        if cur.in_wildcard {
            *cur = PendingHost::default();
            return;
        }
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

        for alias in &cur.names {
            if alias.is_empty()
                || alias.contains('*')
                || alias.contains('?')
                || alias.starts_with('!')
            {
                continue;
            }
            if existing_names.contains(alias) {
                *skipped += 1;
                continue;
            }
            let host = if cur.host.trim().is_empty() {
                alias.clone()
            } else {
                cur.host.clone()
            };
            existing_names.insert(alias.clone());
            imported.push(Node {
                name: alias.clone(),
                group: "Imported".to_string(),
                host,
                port,
                user: user.clone(),
                auth_type,
                pass: String::new(),
                keypath: keypath.clone(),
                tags: String::new(),
                jump: jump.clone(),
                probe: None,
                keepalive_secs: None,
                forwards: Vec::new(),
            });
        }
        *cur = PendingHost::default();
    };

    for raw_line in ssh_cfg.lines() {
        let line = strip_ssh_comment(raw_line);
        if line.is_empty() {
            continue;
        }
        let Some((kw, val)) = split_ssh_directive(line) else {
            continue;
        };

        match kw.as_str() {
            "host" => {
                flush(
                    &mut cur,
                    &defaults,
                    &mut existing_names,
                    &mut imported,
                    &mut skipped,
                );
                let tokens: Vec<String> = val
                    .split_whitespace()
                    .map(|s| unquote_ssh_val(s).to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                cur.in_wildcard = tokens.len() == 1 && tokens[0] == "*";
                cur.names = tokens;
            }
            "hostname" => {
                if !cur.in_wildcard {
                    cur.host = unquote_ssh_val(val).to_string();
                }
            }
            "port" => {
                if let Ok(p) = unquote_ssh_val(val).parse::<u16>() {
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
                let cleaned = unquote_ssh_val(val).to_string();
                if cur.in_wildcard {
                    defaults.user = Some(cleaned);
                } else {
                    cur.user = Some(cleaned);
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

/// Produce a redacted YAML string with plaintext `pass` values replaced by `***REDACTED***`.
/// Secret references (`(env:VAR)`, `${VAR}`, `(cmd:...)`) are preserved as-is.
pub fn redact_config_passwords_str(cfg: &ConfigFile) -> String {
    let mut out = t!("import.redacted_header");
    for node in &cfg.nodes {
        let mut masked = node.clone();
        let p = masked.pass.trim();
        if !p.is_empty() && !is_secret_reference(p) {
            masked.pass = "***REDACTED***".to_string();
        }
        out = append_node_preserving_comments(&out, &masked);
    }
    out
}

fn sanitize_ssh_config_value(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub fn export_ssh_config_str(cfg: &ConfigFile) -> String {
    let mut out = t!("import.generated_header");
    for node in &cfg.nodes {
        out.push('\n');
        out.push_str(&format!("Host {}\n", sanitize_ssh_config_value(&node.name)));
        out.push_str(&format!(
            "    HostName {}\n",
            sanitize_ssh_config_value(&node.host)
        ));
        out.push_str(&format!("    Port {}\n", node.port));
        if !node.user.is_empty() {
            out.push_str(&format!(
                "    User {}\n",
                sanitize_ssh_config_value(&node.user)
            ));
        }
        if node.auth_type == AuthType::Key && !node.keypath.is_empty() {
            out.push_str(&format!(
                "    IdentityFile {}\n",
                sanitize_ssh_config_value(&node.keypath)
            ));
        }
        if let Some(jump) = node.jump.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!(
                "    ProxyJump {}\n",
                sanitize_ssh_config_value(jump.trim())
            ));
        }
        if !node.group.is_empty() && node.group != "Default" {
            out.push_str(&format!(
                "    # Group: {}\n",
                sanitize_ssh_config_value(&node.group)
            ));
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
        return Err(AppError::Message(t!("import.empty_input")));
    }
    let bytes = STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|_| AppError::Message(t!("import.invalid_base64").to_string()))?;
    String::from_utf8(bytes).map_err(|_| AppError::Message(t!("import.not_utf8").to_string()))
}
