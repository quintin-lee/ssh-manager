use crate::error::AppError;
use std::fs;
use std::path::Path;

const MAX_HISTORY_ENTRIES: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub name: String,
    pub host: String,
    pub ts: i64,
}

pub fn default_history_path(home: &Path) -> std::path::PathBuf {
    home.join(".cache").join("ssh-manager-history")
}

pub fn record_connection(
    history_path: &Path,
    name: &str,
    host: &str,
    ts: i64,
) -> Result<(), AppError> {
    if let Some(parent) = history_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut lines: Vec<String> = if history_path.is_file() {
        fs::read_to_string(history_path)?
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter(|line| {
                let mut parts = line.splitn(3, '|');
                let n = parts.next().unwrap_or("");
                let h = parts.next().unwrap_or("");
                !(n == name && h == host)
            })
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };

    lines.push(format!("{name}|{host}|{ts}"));
    if lines.len() > MAX_HISTORY_ENTRIES {
        let drop_count = lines.len() - MAX_HISTORY_ENTRIES;
        lines.drain(0..drop_count);
    }

    let tmp_path = history_path.with_extension(format!("tmp.{}", std::process::id()));
    let mut out = lines.join("\n");
    out.push('\n');
    fs::write(&tmp_path, out)?;
    fs::rename(&tmp_path, history_path)?;
    Ok(())
}

pub fn load_recent_connections(history_path: &Path, limit: usize) -> Vec<HistoryEntry> {
    let Ok(raw) = fs::read_to_string(history_path) else {
        return Vec::new();
    };
    raw.lines()
        .rev()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '|');
            let name = parts.next()?.trim();
            let host = parts.next()?.trim();
            let ts = parts.next()?.trim().parse::<i64>().ok()?;
            if name.is_empty() || host.is_empty() {
                return None;
            }
            Some(HistoryEntry {
                name: name.to_string(),
                host: host.to_string(),
                ts,
            })
        })
        .take(limit)
        .collect()
}
