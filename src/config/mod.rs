pub mod model;
pub mod secret;
pub mod writer;

use crate::error::AppError;
use crate::t;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SYSTEM_CONFIG_PATH: &str = "/etc/ssh-manager/config.yaml";
const MAX_BACKUPS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub path: PathBuf,
    pub read_only: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionNote {
    Ok,
    Notice(String),
}

pub fn default_user_config_path(home: &Path) -> PathBuf {
    home.join(".config").join("ssh-manager").join("config.yaml")
}

pub fn resolve_existing_config(
    cli_arg: Option<&Path>,
    env_val: Option<&str>,
    home: &Path,
    cwd: &Path,
) -> Option<PathBuf> {
    resolve_existing_config_with_etc(cli_arg, env_val, home, cwd, Path::new(SYSTEM_CONFIG_PATH))
}

pub fn resolve_existing_config_with_etc(
    cli_arg: Option<&Path>,
    env_val: Option<&str>,
    home: &Path,
    cwd: &Path,
    etc_path: &Path,
) -> Option<PathBuf> {
    if let Some(cli) = cli_arg {
        return Some(cli.to_path_buf());
    }
    if let Some(env_p) = env_val.filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(env_p));
    }

    let user_conf = default_user_config_path(home);
    if user_conf.is_file() {
        return Some(user_conf);
    }
    if etc_path.is_file() {
        return Some(etc_path.to_path_buf());
    }
    let cwd_conf = cwd.join("config.yaml");
    if cwd_conf.is_file() {
        return Some(cwd_conf);
    }
    None
}

pub fn init_config(
    cli_arg: Option<&Path>,
    env_val: Option<&str>,
    home: &Path,
    cwd: &Path,
) -> Result<ResolvedConfig, AppError> {
    init_config_with_etc(cli_arg, env_val, home, cwd, Path::new(SYSTEM_CONFIG_PATH))
}

pub fn init_config_with_etc(
    cli_arg: Option<&Path>,
    env_val: Option<&str>,
    home: &Path,
    cwd: &Path,
    etc_path: &Path,
) -> Result<ResolvedConfig, AppError> {
    let user_conf = default_user_config_path(home);
    let user_conf_dir = user_conf
        .parent()
        .ok_or_else(|| AppError::Message("Invalid user config path".to_string()))?;

    let (mut target, explicit) = if let Some(cli) = cli_arg {
        (cli.to_path_buf(), true)
    } else if let Some(env_p) = env_val.filter(|s| !s.trim().is_empty()) {
        (PathBuf::from(env_p), true)
    } else if user_conf.is_file() {
        (user_conf.clone(), false)
    } else if etc_path.is_file() {
        (etc_path.to_path_buf(), false)
    } else if cwd.join("config.yaml").is_file() {
        (cwd.join("config.yaml"), false)
    } else {
        (user_conf.clone(), false)
    };

    let _ = fs::create_dir_all(user_conf_dir);
    let mut notes = Vec::new();
    let mut read_only = false;

    let is_etc_target = target == etc_path || target.starts_with("/etc/");
    if !explicit && is_etc_target {
        if target.is_file() {
            if fs::File::open(&target).is_err() {
                return Err(AppError::ConfigUnreadable(target.display().to_string()));
            }
            if !user_conf.is_file() {
                match fs::copy(&target, &user_conf) {
                    Ok(_) => {
                        let _ = enforce_permissions_600(&user_conf);
                        notes.push(format!("Copied system config to user dir: {}", user_conf.display()));
                        target = user_conf;
                    }
                    Err(_) => {
                        read_only = true;
                        notes.push("Using read-only system config file (cannot save changes)".to_string());
                        let raw = fs::read_to_string(&target)?;
                        model::validate_config_str(&raw)?;
                    }
                }
            } else {
                target = user_conf;
            }
        } else {
            fs::create_dir_all(user_conf_dir)?;
            fs::write(&user_conf, "nodes:\n")?;
            let _ = enforce_permissions_600(&user_conf);
            notes.push(format!("Created user config file: {}", user_conf.display()));
            target = user_conf;
        }
    } else if !target.is_file() {
        let parent = target.parent().unwrap_or(cwd);
        if parent.exists() && is_dir_readonly(parent) {
            if !explicit && !is_dir_readonly(user_conf_dir) {
                target = user_conf;
            } else {
                return Err(AppError::Message(format!(
                    "Error: directory {} is not writable",
                    parent.display()
                )));
            }
        }
        if let Some(p) = target.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&target, "nodes:\n")?;
        let _ = enforce_permissions_600(&target);
        notes.push(format!("Created default config file: {}", target.display()));
    } else if fs::File::open(&target).is_err() {
        return Err(AppError::ConfigUnreadable(target.display().to_string()));
    }

    if !read_only {
        if let PermissionNote::Notice(msg) = enforce_permissions_600(&target)? {
            notes.push(msg);
        }
    }

    Ok(ResolvedConfig {
        path: target,
        read_only,
        notes,
    })
}

fn is_dir_readonly(dir: &Path) -> bool {
    let probe = dir.join(format!(".sshm-write-test-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            false
        }
        Err(_) => true,
    }
}

pub fn enforce_permissions_600(path: &Path) -> Result<PermissionNote, AppError> {
    if !path.is_file() {
        return Ok(PermissionNote::Ok);
    }

    let meta = fs::metadata(path)?;
    let file_uid = meta.uid();
    let current_uid = unsafe { libc::geteuid() };

    if path.starts_with("/etc/") && current_uid != 0 {
        return Ok(PermissionNote::Notice(
            "Notice: config file is in /etc directory, non-root user cannot set 600 permissions".to_string(),
        ));
    }

    if file_uid == current_uid {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(PermissionNote::Ok)
    } else {
        Ok(PermissionNote::Notice(format!(
            "Notice: config file {} does not belong to current user, cannot set 600 permissions",
            path.display()
        )))
    }
}

pub fn backup_config(path: &Path) -> Result<(), AppError> {
    if !path.is_file() {
        return Ok(());
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| AppError::Message(t!("err.config_invalid_filename").to_string()))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));

    let mut bak_path = parent.join(format!("{file_name}.bak.{ts}"));
    if bak_path.exists() {
        let mut seq = 1usize;
        loop {
            let candidate = parent.join(format!("{file_name}.bak.{ts}.{seq:04}"));
            if !candidate.exists() {
                bak_path = candidate;
                break;
            }
            seq += 1;
        }
    }

    fs::copy(path, &bak_path)?;
    let _ = fs::set_permissions(&bak_path, fs::Permissions::from_mode(0o600));

    let prefix = format!("{file_name}.bak.");
    let mut backups: Vec<(SystemTime, String, PathBuf)> = fs::read_dir(parent)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if name.starts_with(&prefix) && entry.path().is_file() {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                Some((mtime, name, entry.path()))
            } else {
                None
            }
        })
        .collect();

    backups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in backups.into_iter().skip(MAX_BACKUPS) {
        let _ = fs::remove_file(old_path);
    }

    Ok(())
}
