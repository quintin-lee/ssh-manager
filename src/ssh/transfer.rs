use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::sftp::{
    temp_download_path, NodeTransferOutcome, SftpClient, TransferProgress, TransferSummary,
};
use crate::ssh::{
    captured_output_string, exec_node_command_with_options, ConnectOptions, ExecIo,
    InteractionPrompt, SerializedPrompter, SharedBufferWriter,
};
use crate::t;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

/// Escape a POSIX shell argument safely using single quotes (`'` -> `'\''`).
pub fn shell_single_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Upload `local_path` to `remote_path` on `node` (SFTP first, falling back to `exec + cat`).
pub async fn upload_file_to_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    local_path: &Path,
    remote_path: &str,
    opts: ConnectOptions,
) -> Result<u64, AppError> {
    let cancel = AtomicBool::new(false);
    let summary = upload_path_to_node(
        cfg,
        node,
        known_hosts_path,
        prompter,
        local_path,
        remote_path,
        false,
        opts,
        &cancel,
        None,
    )
    .await?;
    Ok(summary.bytes)
}

/// Upload a local file or directory (`recursive`) using native SFTP, falling back to `exec + cat`
/// for a single regular file if the remote server does not support the `sftp` subsystem.
#[allow(clippy::too_many_arguments)]
pub async fn upload_path_to_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    local_path: &Path,
    remote_path: &str,
    recursive: bool,
    opts: ConnectOptions,
    cancel: &AtomicBool,
    on_progress: Option<&mut (dyn FnMut(TransferProgress) + Send)>,
) -> Result<TransferSummary, AppError> {
    if !local_path.exists() {
        return Err(AppError::Message(t!(
            "transfer.local_path_not_found",
            "path",
            local_path.display().to_string()
        )));
    }
    if remote_path.trim().is_empty() {
        return Err(AppError::Message(
            t!("transfer.remote_path_empty").to_string(),
        ));
    }

    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    match SftpClient::connect_node(cfg, node, known_hosts_path, &home, prompter, opts.clone()).await
    {
        Ok(client) => {
            let mut noop = |_p: TransferProgress| {};
            let cb: &mut (dyn FnMut(TransferProgress) + Send) = match on_progress {
                Some(f) => f,
                None => &mut noop,
            };
            let summary = client
                .upload_path(local_path, remote_path, recursive, cancel, cb)
                .await;
            let _ = client.close().await;
            return summary;
        }
        Err(err) => {
            if !local_path.is_file() {
                return Err(err);
            }
            if !is_sftp_subsystem_unavailable(&err) {
                return Err(err);
            }
            eprintln!("{}", t!("transfer.sftp_hint", "err", err.to_string()));
        }
    }

    let bytes = exec_upload_file_fallback(
        cfg,
        node,
        known_hosts_path,
        prompter,
        local_path,
        remote_path,
        opts,
    )
    .await?;
    Ok(TransferSummary {
        files: 1,
        bytes,
        used_sftp: false,
    })
}

fn exec_upload_fallback_command(remote_path: &str) -> String {
    let quoted = shell_single_quote(remote_path);
    format!(
        "umask 077; target={quoted}; tmp=$(mktemp \"${{target}}.sshm-tmp.XXXXXX\") || exit 1; trap 'rm -f \"$tmp\"' EXIT HUP INT TERM; if cat > \"$tmp\"; then sync \"$tmp\" 2>/dev/null || sync 2>/dev/null || true; mv -f \"$tmp\" \"$target\"; else rm -f \"$tmp\"; exit 1; fi"
    )
}

async fn exec_upload_file_fallback(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    local_path: &Path,
    remote_path: &str,
    opts: ConnectOptions,
) -> Result<u64, AppError> {
    if !local_path.is_file() {
        return Err(AppError::Message(t!(
            "transfer.local_file_not_found",
            "path",
            local_path.display().to_string()
        )));
    }
    let meta = fs::metadata(local_path)?;
    let total_bytes = meta.len();
    let file = tokio::fs::File::open(local_path).await?;

    let out_buf = Arc::new(Mutex::new(Vec::new()));
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let io = ExecIo::Piped {
        stdin: Box::new(file),
        stdout: Box::new(SharedBufferWriter(out_buf)),
        stderr: Box::new(SharedBufferWriter(Arc::clone(&err_buf))),
    };

    let cmd = exec_upload_fallback_command(remote_path);
    let code =
        exec_node_command_with_options(cfg, node, known_hosts_path, prompter, &cmd, io, opts)
            .await?;
    if code != 0 {
        let stderr = captured_output_string(&err_buf).trim().to_string();
        return Err(AppError::Message(if stderr.is_empty() {
            t!("transfer.remote_upload_failed", "code", code.to_string()).to_string()
        } else {
            t!(
                "transfer.remote_upload_failed_stderr",
                "code",
                code.to_string(),
                "stderr",
                stderr
            )
        }));
    }

    Ok(total_bytes)
}

/// Download `remote_path` from `node` into `local_path` atomically (SFTP first, falling back to `exec + cat`).
pub async fn download_file_from_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    remote_path: &str,
    local_path: &Path,
    opts: ConnectOptions,
) -> Result<u64, AppError> {
    let cancel = AtomicBool::new(false);
    let summary = download_path_from_node(
        cfg,
        node,
        known_hosts_path,
        prompter,
        remote_path,
        local_path,
        false,
        opts,
        &cancel,
        None,
    )
    .await?;
    Ok(summary.bytes)
}

/// Download a remote file or directory (`recursive`) via native SFTP, falling back to `exec + cat`
/// for single regular files when the remote SFTP subsystem is unavailable.
#[allow(clippy::too_many_arguments)]
pub async fn download_path_from_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    remote_path: &str,
    local_path: &Path,
    recursive: bool,
    opts: ConnectOptions,
    cancel: &AtomicBool,
    on_progress: Option<&mut (dyn FnMut(TransferProgress) + Send)>,
) -> Result<TransferSummary, AppError> {
    if remote_path.trim().is_empty() {
        return Err(AppError::Message(
            t!("transfer.remote_source_empty").to_string(),
        ));
    }

    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    match SftpClient::connect_node(cfg, node, known_hosts_path, &home, prompter, opts.clone()).await
    {
        Ok(client) => {
            let mut noop = |_p: TransferProgress| {};
            let cb: &mut (dyn FnMut(TransferProgress) + Send) = match on_progress {
                Some(f) => f,
                None => &mut noop,
            };
            let summary = client
                .download_path(remote_path, local_path, recursive, cancel, cb)
                .await;
            let _ = client.close().await;
            return summary;
        }
        Err(err) => {
            if recursive || !is_sftp_subsystem_unavailable(&err) {
                return Err(err);
            }
            eprintln!("{}", t!("transfer.sftp_hint", "err", err.to_string()));
        }
    }

    let bytes = exec_download_file_fallback(
        cfg,
        node,
        known_hosts_path,
        prompter,
        remote_path,
        local_path,
        opts,
    )
    .await?;
    Ok(TransferSummary {
        files: 1,
        bytes,
        used_sftp: false,
    })
}

async fn exec_download_file_fallback(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    remote_path: &str,
    local_path: &Path,
    opts: ConnectOptions,
) -> Result<u64, AppError> {
    if let Some(parent) = local_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_download_path(local_path);
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let std_file = open.open(&tmp_path)?;
    let tmp_file = tokio::fs::File::from_std(std_file);

    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let io = ExecIo::Piped {
        stdin: Box::new(tokio::io::empty()),
        stdout: Box::new(tmp_file),
        stderr: Box::new(SharedBufferWriter(Arc::clone(&err_buf))),
    };

    let cmd = format!("cat {}", shell_single_quote(remote_path));
    let res =
        exec_node_command_with_options(cfg, node, known_hosts_path, prompter, &cmd, io, opts).await;
    match res {
        Ok(0) => {
            let bytes = match fs::File::open(&tmp_path) {
                Ok(f) => {
                    f.sync_all()?;
                    f.metadata()?.len()
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(e.into());
                }
            };
            if let Err(e) = fs::rename(&tmp_path, local_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(e.into());
            }
            Ok(bytes)
        }
        Ok(code) => {
            let _ = fs::remove_file(&tmp_path);
            let stderr = captured_output_string(&err_buf).trim().to_string();
            Err(AppError::Message(if stderr.is_empty() {
                t!("transfer.remote_download_failed", "code", code.to_string()).to_string()
            } else {
                t!(
                    "transfer.remote_download_failed_stderr",
                    "code",
                    code.to_string(),
                    "stderr",
                    stderr
                )
            }))
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}

fn is_sftp_subsystem_unavailable(err: &AppError) -> bool {
    let msg = err.to_string();
    msg.contains(&t!("transfer.sftp_subsystem_failed"))
        || msg.contains(&t!("transfer.sftp_session_init_failed"))
        || msg.contains(&t!("transfer.sftp_channel_open_failed"))
}

/// Upload `local_path` to multiple nodes concurrently, bounded by `max_parallel`.
#[allow(clippy::too_many_arguments)]
pub async fn upload_path_to_nodes_parallel(
    cfg: &ConfigFile,
    nodes: &[Node],
    known_hosts_path: &Path,
    prompter: Arc<dyn InteractionPrompt>,
    local_path: &Path,
    remote_path: &str,
    recursive: bool,
    max_parallel: usize,
    opts: ConnectOptions,
) -> Vec<NodeTransferOutcome> {
    if nodes.is_empty() {
        return Vec::new();
    }

    let cfg_arc = Arc::new(cfg.clone());
    let kh_arc = Arc::new(known_hosts_path.to_path_buf());
    let local_arc = Arc::new(local_path.to_path_buf());
    let remote_arc = Arc::new(remote_path.to_string());
    let sem = Arc::new(Semaphore::new(max_parallel.max(1)));
    let serialized_prompter = Arc::new(SerializedPrompter {
        inner: prompter,
        lock: Mutex::new(()),
    });

    let mut join_set = JoinSet::new();
    for (idx, node) in nodes.iter().cloned().enumerate() {
        let cfg_c = Arc::clone(&cfg_arc);
        let kh_c = Arc::clone(&kh_arc);
        let local_c = Arc::clone(&local_arc);
        let remote_c = Arc::clone(&remote_arc);
        let sem_c = Arc::clone(&sem);
        let prompt_c = Arc::clone(&serialized_prompter);
        let opts_c = opts.clone();

        join_set.spawn(async move {
            let _permit = sem_c.acquire_owned().await.ok();
            let cancel = AtomicBool::new(false);
            let outcome = match upload_path_to_node(
                &cfg_c,
                &node,
                &kh_c,
                prompt_c.as_ref(),
                &local_c,
                &remote_c,
                recursive,
                opts_c,
                &cancel,
                None,
            )
            .await
            {
                Ok(summary) => NodeTransferOutcome {
                    node: node.name,
                    host: node.host,
                    ok: true,
                    files: summary.files,
                    bytes: summary.bytes,
                    error: None,
                },
                Err(err) => NodeTransferOutcome {
                    node: node.name,
                    host: node.host,
                    ok: false,
                    files: 0,
                    bytes: 0,
                    error: Some(err.to_string()),
                },
            };
            (idx, outcome)
        });
    }

    let mut collected = Vec::with_capacity(nodes.len());
    while let Some(joined) = join_set.join_next().await {
        if let Ok(item) = joined {
            collected.push(item);
        }
    }
    collected.sort_by_key(|(idx, _)| *idx);
    collected.into_iter().map(|(_, outcome)| outcome).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    #[test]
    fn fallback_upload_uses_private_unpredictable_temp_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("uploaded file.txt");
        let cmd = exec_upload_fallback_command(&target.display().to_string());
        // Force a permissive surrounding shell umask so the script itself must
        // tighten permissions for the temporary file.
        let script = format!("umask 022; {cmd}");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"secret-upload")
            .unwrap();
        let status = child.wait().unwrap();
        assert!(status.success());
        assert_eq!(fs::read(&target).unwrap(), b"secret-upload");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
    }
}
