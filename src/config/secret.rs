use crate::t;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretResult {
    Resolved(String),
    MissingEnv(String),
    CommandFailed(String),
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Returns `true` when `raw` uses `(env:VAR)`, `${VAR}`, or `(cmd:...)` rather than a literal secret.
pub fn is_secret_reference(raw: &str) -> bool {
    let trimmed = raw.trim();
    (trimmed.starts_with("(env:") && trimmed.ends_with(')'))
        || (trimmed.starts_with("${") && trimmed.ends_with('}'))
        || (trimmed.starts_with("(cmd:") && trimmed.ends_with(')'))
}

pub fn resolve_password<F>(raw: &str, lookup: F) -> SecretResult
where
    F: Fn(&str) -> Option<String>,
{
    resolve_password_with(raw, lookup, |cmd| {
        Err(format!("command secrets unsupported in pure lookup: {cmd}"))
    })
}

/// Resolve `(env:VAR)`, `${VAR}`, or `(cmd:...)` secret expressions using injected resolvers.
pub fn resolve_password_with<F, C>(raw: &str, lookup: F, exec_cmd: C) -> SecretResult
where
    F: Fn(&str) -> Option<String>,
    C: FnOnce(&str) -> Result<String, String>,
{
    let trimmed = raw.trim();
    if let Some(cmd_raw) = trimmed
        .strip_prefix("(cmd:")
        .and_then(|s| s.strip_suffix(')'))
    {
        let cmd = cmd_raw.trim();
        if cmd.is_empty() {
            return SecretResult::CommandFailed(t!("err.secret_empty_cmd").to_string());
        }
        return match exec_cmd(cmd) {
            Ok(val) => SecretResult::Resolved(val),
            Err(err) => SecretResult::CommandFailed(err),
        };
    }

    let var_name = trimmed
        .strip_prefix("(env:")
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')))
        .map(str::trim);

    if let Some(name) = var_name.filter(|n| is_valid_env_name(n)) {
        match lookup(name) {
            Some(val) => SecretResult::Resolved(val),
            None => SecretResult::MissingEnv(name.to_string()),
        }
    } else {
        SecretResult::Resolved(raw.to_string())
    }
}

/// Execute a dynamic secret shell command via `sh -c` and return trimmed stdout.
pub fn run_secret_command(cmd: &str) -> Result<String, String> {
    let out = std::process::Command::new("sh")
        .args(["-c", cmd])
        .output()
        .map_err(|e| t!("err.secret_cmd_failed", "cmd", cmd, "e", &e.to_string()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            t!(
                "err.secret_cmd_exit",
                "code",
                &format!("{:?}", out.status.code())
            )
            .to_string()
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(&['\r', '\n'][..])
        .to_string())
}

pub fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}
