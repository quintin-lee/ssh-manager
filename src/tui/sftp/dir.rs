use crate::t;
use crate::error::AppError;
use crate::tui::sftp::model::FileItem;
use std::path::{Path, PathBuf};

/// 读取本地目录并构建 FileItem 列表。
pub fn read_local_dir(dir: &Path) -> Result<Vec<FileItem>, AppError> {
    let mut entries: Vec<FileItem> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let name = entry.file_name().to_string_lossy().to_string();
        entries.push(FileItem {
            name,
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            size: meta.len(),
            permissions: (meta.permissions().readonly() as u32 * 0o444) | 0o666,
        });
    }
    entries.sort_by(|a, b| {
        let a_dir = a.is_dir as i32;
        let b_dir = b.is_dir as i32;
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// 解析本地 goto 路径（支持 ~, ~/..., -, .., 相对路径）。
pub fn resolve_local_goto_path(
    path: &str,
    current: &Path,
    prev: Option<&Path>,
    root: &Path,
) -> Result<PathBuf, AppError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(AppError::Message(t!("tui.sftp_path_empty").into()));
    }

    let result: PathBuf = if trimmed == "~" {
        root.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        root.join(rest)
    } else if trimmed == "-" {
        match prev {
            Some(p) => p.to_path_buf(),
            None => return Err(AppError::Message(t!("tui.sftp.dir.no_prev").into())),
        }
    } else if trimmed == ".." {
        current.parent().unwrap_or(root).to_path_buf()
    } else if trimmed.starts_with("..") {
        current.parent().unwrap_or(root).join(&trimmed[3..])
    } else if trimmed.starts_with('/') {
        PathBuf::from(trimmed)
    } else {
        current.join(trimmed)
    };

    Ok(result)
}

/// 解析远程 goto 路径（支持 ~, ~/..., -, .., 相对路径）。
pub fn resolve_remote_goto_path(
    path: &str,
    current: &str,
    prev: Option<&str>,
    home: &str,
) -> Result<String, AppError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(AppError::Message(t!("tui.sftp_path_empty").into()));
    }

    let result: String = if trimmed == "~" {
        home.to_string()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("{}/{}", home, rest)
    } else if trimmed == "-" {
        match prev {
            Some(p) => p.to_string(),
            None => return Err(AppError::Message(t!("tui.sftp.dir.no_prev").into())),
        }
    } else if trimmed == ".." {
        crate::ssh::sftp::remote_parent(current)
    } else if trimmed.starts_with("..") {
        let parent = crate::ssh::sftp::remote_parent(current);
        let rest = &trimmed[3..];
        if rest.is_empty() {
            parent
        } else if rest.starts_with('/') {
            format!("{}{}", parent, rest)
        } else {
            format!("{}/{}", parent, rest)
        }
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        if current == "/" {
            format!("/{}", trimmed)
        } else {
            format!("{}/{}", current, trimmed)
        }
    };

    Ok(result)
}

/// Filter visible entries (by hide/show and filter keyword).
pub fn filtered_items<'a>(
    items: &'a [FileItem],
    show_hidden: bool,
    filter: &str,
) -> Vec<&'a FileItem> {
    let q = filter.trim();
    if q.is_empty() {
        items
            .iter()
            .filter(|i| show_hidden || !i.name.starts_with('.'))
            .collect()
    } else {
        let ql = q.to_ascii_lowercase();
        items
            .iter()
            .filter(|i| {
                (show_hidden || !i.name.starts_with('.'))
                    && i.name.to_ascii_lowercase().contains(&ql)
            })
            .collect()
    }
}

/// 记录目录历史（去重并保持顺序）。
pub fn record_dir_history(hist: &mut Vec<String>, path: String) {
    if hist.iter().any(|h| h.as_str() == path) {
        hist.retain(|h| h.as_str() != path);
    }
    hist.insert(0, path);
    if hist.len() > 50 {
        hist.truncate(50);
    }
}
