use crate::config::write_private_atomic;
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

const MAX_HISTORY_ENTRIES: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub name: String,
    pub host: String,
    pub ts: i64,
}

fn parse_history_line(line: &str) -> Option<HistoryEntry> {
    if let Ok(entry) = serde_json::from_str::<HistoryEntry>(line) {
        if !entry.name.is_empty() && !entry.host.is_empty() {
            return Some(entry);
        }
        return None;
    }
    // Backward compatibility with legacy `name|host|ts` lines.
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

    let mut entries: Vec<HistoryEntry> = if history_path.is_file() {
        fs::read_to_string(history_path)?
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(parse_history_line)
            .filter(|entry| !(entry.name == name && entry.host == host))
            .collect()
    } else {
        Vec::new()
    };

    entries.push(HistoryEntry {
        name: name.to_string(),
        host: host.to_string(),
        ts,
    });
    if entries.len() > MAX_HISTORY_ENTRIES {
        let drop_count = entries.len() - MAX_HISTORY_ENTRIES;
        entries.drain(0..drop_count);
    }

    let mut out = String::new();
    for entry in entries {
        out.push_str(&serde_json::to_string(&entry).map_err(|e| AppError::Message(e.to_string()))?);
        out.push('\n');
    }
    write_private_atomic(history_path, out.as_bytes())?;
    Ok(())
}

pub fn load_recent_connections(history_path: &Path, limit: usize) -> Vec<HistoryEntry> {
    let Ok(raw) = fs::read_to_string(history_path) else {
        return Vec::new();
    };
    raw.lines()
        .rev()
        .filter_map(parse_history_line)
        .take(limit)
        .collect()
}
