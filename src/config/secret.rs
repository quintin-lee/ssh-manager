use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretResult {
    Resolved(String),
    MissingEnv(String),
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn resolve_password<F>(raw: &str, lookup: F) -> SecretResult
where
    F: Fn(&str) -> Option<String>,
{
    let var_name = if let Some(inner) = raw.strip_prefix("(env:").and_then(|s| s.strip_suffix(')'))
    {
        Some(inner)
    } else if let Some(inner) = raw.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        Some(inner)
    } else {
        None
    };

    if let Some(name) = var_name.filter(|n| is_valid_env_name(n)) {
        match lookup(name) {
            Some(val) => SecretResult::Resolved(val),
            None => SecretResult::MissingEnv(name.to_string()),
        }
    } else {
        SecretResult::Resolved(raw.to_string())
    }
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
