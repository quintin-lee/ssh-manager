use crate::ssh::sftp::{format_byte_size, SftpClient, TransferOptions, TransferProgress};
use crate::ssh::ConnectOptions;
use crate::t;
use crate::tui::session::SftpReqTx;
use crate::tui::sftp::model::{FileItem, SftpModalState, SftpWorkerCmd, SftpWorkerEvent};
use crate::tui::{AuthPromptRequest, TuiPrompter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

pub const MAX_EDIT_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Open SFTP by reusing an active terminal tab's SSH handle (zero re-auth).
pub fn spawn_sftp_worker_from_tab(
    rt: &tokio::runtime::Runtime,
    node: crate::config::model::Node,
    local_dir: PathBuf,
    sftp_req_tx: SftpReqTx,
) -> SftpModalState {
    let mut state = SftpModalState::new_offline(&node, local_dir, true);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let cancel_flag = Arc::clone(&state.cancel_flag);
    let handle = rt.spawn(async move {
        let (reply_tx, reply_rx) = oneshot::channel();
        if sftp_req_tx.send(reply_tx).is_err() {
            let _ = ev_tx.send(SftpWorkerEvent::Error(t!("ui.sftp.channel_closed")));
            return;
        }
        let client = match reply_rx.await {
            Ok(Ok(c)) => c,
            Ok(Err(err)) => {
                let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                return;
            }
            Err(_) => {
                let _ = ev_tx.send(SftpWorkerEvent::Error(t!("tui.sftp_channel_interrupted")));
                return;
            }
        };
        run_sftp_worker_loop(client, true, cmd_rx, ev_tx, cancel_flag).await;
    });
    state.cmd_tx = Some(cmd_tx);
    state.event_rx = Some(ev_rx);
    state.worker_abort = Some(handle.abort_handle());
    state
}

/// Open SFTP by connecting in the background via `establish_connection` + `TuiPrompter`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_sftp_worker_connect(
    rt: &tokio::runtime::Runtime,
    cfg: &crate::config::model::ConfigFile,
    node: &crate::config::model::Node,
    known_hosts_path: &Path,
    home: &Path,
    auth_tx: &std::sync::mpsc::Sender<AuthPromptRequest>,
    local_dir: PathBuf,
) -> SftpModalState {
    let mut state = SftpModalState::new_offline(node, local_dir, false);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let cancel_flag = Arc::clone(&state.cancel_flag);

    let cfg_c = cfg.clone();
    let node_c = node.clone();
    let kh_c = known_hosts_path.to_path_buf();
    let home_c = home.to_path_buf();
    let prompter = TuiPrompter {
        tx: auth_tx.clone(),
    };
    let handle = rt.spawn(async move {
        match SftpClient::connect_node(
            &cfg_c,
            &node_c,
            &kh_c,
            &home_c,
            &prompter,
            ConnectOptions::for_node(&node_c),
        )
        .await
        {
            Ok(client) => {
                run_sftp_worker_loop(client, false, cmd_rx, ev_tx, cancel_flag).await;
            }
            Err(err) => {
                let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
            }
        }
    });

    state.cmd_tx = Some(cmd_tx);
    state.event_rx = Some(ev_rx);
    state.worker_abort = Some(handle.abort_handle());
    state
}

pub(crate) async fn run_sftp_worker_loop(
    client: SftpClient,
    reused_tab: bool,
    mut cmd_rx: mpsc::UnboundedReceiver<SftpWorkerCmd>,
    ev_tx: mpsc::UnboundedSender<SftpWorkerEvent>,
    cancel_flag: Arc<AtomicBool>,
) {
    let cwd = client
        .canonicalize(".")
        .await
        .unwrap_or_else(|_| "/".to_string());
    let entries = match client.list_dir(&cwd).await {
        Ok(list) => list.into_iter().map(FileItem::from).collect(),
        Err(err) => {
            let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
            let _ = client.close().await;
            return;
        }
    };
    let _ = ev_tx.send(SftpWorkerEvent::Connected {
        cwd,
        entries,
        reused_tab,
    });

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            SftpWorkerCmd::Close => break,
            SftpWorkerCmd::ListRemote(path) => {
                let resolved = client.canonicalize(&path).await.unwrap_or(path);
                if !client.is_dir(&resolved).await {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(t!(
                        "tui.sftp_remote_not_dir",
                        "resolved",
                        resolved
                    )));
                    continue;
                }
                match client.list_dir(&resolved).await {
                    Ok(list) => {
                        let _ = ev_tx.send(SftpWorkerEvent::RemoteDir {
                            cwd: resolved,
                            entries: list.into_iter().map(FileItem::from).collect(),
                        });
                    }
                    Err(err) => {
                        let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                    }
                }
            }
            SftpWorkerCmd::Upload {
                job_id,
                items,
                resume,
            } => {
                cancel_flag.store(false, Ordering::Relaxed);
                let _ = ev_tx.send(SftpWorkerEvent::JobStarted { job_id });
                let opts = TransferOptions {
                    resume,
                    skip_unchanged: false,
                };
                let total_items = items.len();
                let mut total_files = 0usize;
                let mut total_bytes = 0u64;
                let mut failed = None;
                let mut last_emit: Option<Instant> = None;
                for (lpath, rpath) in items {
                    let ev_tx_c = ev_tx.clone();
                    let base_bytes = total_bytes;
                    let mut on_prog = |p: TransferProgress| {
                        let done_all = p.file_total > 0 && p.file_bytes >= p.file_total;
                        let now = Instant::now();
                        if done_all
                            || last_emit
                                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
                        {
                            last_emit = Some(now);
                            let _ = ev_tx_c.send(SftpWorkerEvent::JobProgress {
                                job_id,
                                bytes_transferred: base_bytes + p.file_bytes,
                                progress: p,
                            });
                        }
                    };
                    match client
                        .upload_path_with_options(
                            &lpath,
                            &rpath,
                            true,
                            opts,
                            &cancel_flag,
                            &mut on_prog,
                        )
                        .await
                    {
                        Ok(s) => {
                            total_files += s.files;
                            total_bytes += s.bytes;
                        }
                        Err(err) => {
                            failed = Some(err.to_string());
                            break;
                        }
                    }
                }
                let was_cancelled = cancel_flag.swap(false, Ordering::Relaxed);
                if let Some(err) = failed {
                    let _ = ev_tx.send(SftpWorkerEvent::JobFailed {
                        job_id,
                        error: err,
                        cancelled: was_cancelled,
                    });
                } else {
                    let _ = ev_tx.send(SftpWorkerEvent::JobDone {
                        job_id,
                        summary: t!(
                            "tui.sftp_upload_done",
                            "verb",
                            if resume {
                                t!("tui.sftp_resume")
                            } else {
                                t!("tui.sftp_upload")
                            },
                            "total_items",
                            total_items.to_string(),
                            "total_files",
                            total_files.to_string(),
                            "size",
                            format_byte_size(total_bytes)
                        ),
                    });
                }
            }
            SftpWorkerCmd::Download {
                job_id,
                items,
                resume,
            } => {
                cancel_flag.store(false, Ordering::Relaxed);
                let _ = ev_tx.send(SftpWorkerEvent::JobStarted { job_id });
                let opts = TransferOptions {
                    resume,
                    skip_unchanged: false,
                };
                let total_items = items.len();
                let mut total_files = 0usize;
                let mut total_bytes = 0u64;
                let mut failed = None;
                let mut last_emit: Option<Instant> = None;
                for (rpath, lpath) in items {
                    let ev_tx_c = ev_tx.clone();
                    let base_bytes = total_bytes;
                    let mut on_prog = |p: TransferProgress| {
                        let done_all = p.file_total > 0 && p.file_bytes >= p.file_total;
                        let now = Instant::now();
                        if done_all
                            || last_emit
                                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
                        {
                            last_emit = Some(now);
                            let _ = ev_tx_c.send(SftpWorkerEvent::JobProgress {
                                job_id,
                                bytes_transferred: base_bytes + p.file_bytes,
                                progress: p,
                            });
                        }
                    };
                    match client
                        .download_path_with_options(
                            &rpath,
                            &lpath,
                            true,
                            opts,
                            &cancel_flag,
                            &mut on_prog,
                        )
                        .await
                    {
                        Ok(s) => {
                            total_files += s.files;
                            total_bytes += s.bytes;
                        }
                        Err(err) => {
                            failed = Some(err.to_string());
                            break;
                        }
                    }
                }
                let was_cancelled = cancel_flag.swap(false, Ordering::Relaxed);
                if let Some(err) = failed {
                    let _ = ev_tx.send(SftpWorkerEvent::JobFailed {
                        job_id,
                        error: err,
                        cancelled: was_cancelled,
                    });
                } else {
                    let _ = ev_tx.send(SftpWorkerEvent::JobDone {
                        job_id,
                        summary: t!(
                            "tui.sftp_upload_done",
                            "verb",
                            if resume {
                                t!("tui.sftp_download_resume")
                            } else {
                                t!("tui.sftp_download")
                            },
                            "total_items",
                            total_items.to_string(),
                            "total_files",
                            total_files.to_string(),
                            "size",
                            format_byte_size(total_bytes)
                        ),
                    });
                }
            }
            SftpWorkerCmd::SyncUpload {
                job_id,
                local_dir,
                remote_dir,
                resume,
            } => {
                cancel_flag.store(false, Ordering::Relaxed);
                let _ = ev_tx.send(SftpWorkerEvent::JobStarted { job_id });
                let mut last_emit: Option<Instant> = None;
                let mut acc_bytes = 0u64;
                let mut last_file_bytes = 0u64;
                let mut last_file = String::new();
                let ev_tx_c = ev_tx.clone();
                let mut on_prog = |p: TransferProgress| {
                    if p.current_file != last_file {
                        acc_bytes += last_file_bytes;
                        last_file = p.current_file.clone();
                    }
                    last_file_bytes = p.file_bytes;
                    let done_all = p.file_total > 0 && p.file_bytes >= p.file_total;
                    let now = Instant::now();
                    if done_all
                        || last_emit
                            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
                    {
                        last_emit = Some(now);
                        let _ = ev_tx_c.send(SftpWorkerEvent::JobProgress {
                            job_id,
                            bytes_transferred: acc_bytes + p.file_bytes,
                            progress: p,
                        });
                    }
                };
                let res = client
                    .sync_upload_dir(&local_dir, &remote_dir, resume, &cancel_flag, &mut on_prog)
                    .await;
                let was_cancelled = cancel_flag.swap(false, Ordering::Relaxed);
                match res {
                    Ok(sync) => {
                        let _ = ev_tx.send(SftpWorkerEvent::JobDone {
                            job_id,
                            summary: t!(
                                "tui.sftp_sync_upload_done",
                                "transferred",
                                sync.transferred_files.to_string(),
                                "skipped",
                                sync.skipped_files.to_string(),
                                "size",
                                format_byte_size(sync.bytes)
                            ),
                        });
                    }
                    Err(err) => {
                        let _ = ev_tx.send(SftpWorkerEvent::JobFailed {
                            job_id,
                            error: err.to_string(),
                            cancelled: was_cancelled,
                        });
                    }
                }
            }
            SftpWorkerCmd::SyncDownload {
                job_id,
                remote_dir,
                local_dir,
                resume,
            } => {
                cancel_flag.store(false, Ordering::Relaxed);
                let _ = ev_tx.send(SftpWorkerEvent::JobStarted { job_id });
                let mut last_emit: Option<Instant> = None;
                let mut acc_bytes = 0u64;
                let mut last_file_bytes = 0u64;
                let mut last_file = String::new();
                let ev_tx_c = ev_tx.clone();
                let mut on_prog = |p: TransferProgress| {
                    if p.current_file != last_file {
                        acc_bytes += last_file_bytes;
                        last_file = p.current_file.clone();
                    }
                    last_file_bytes = p.file_bytes;
                    let done_all = p.file_total > 0 && p.file_bytes >= p.file_total;
                    let now = Instant::now();
                    if done_all
                        || last_emit
                            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
                    {
                        last_emit = Some(now);
                        let _ = ev_tx_c.send(SftpWorkerEvent::JobProgress {
                            job_id,
                            bytes_transferred: acc_bytes + p.file_bytes,
                            progress: p,
                        });
                    }
                };
                let res = client
                    .sync_download_dir(&remote_dir, &local_dir, resume, &cancel_flag, &mut on_prog)
                    .await;
                let was_cancelled = cancel_flag.swap(false, Ordering::Relaxed);
                match res {
                    Ok(sync) => {
                        let _ = ev_tx.send(SftpWorkerEvent::JobDone {
                            job_id,
                            summary: t!(
                                "tui.sftp_sync_download_done",
                                "transferred",
                                sync.transferred_files.to_string(),
                                "skipped",
                                sync.skipped_files.to_string(),
                                "size",
                                format_byte_size(sync.bytes)
                            ),
                        });
                    }
                    Err(err) => {
                        let _ = ev_tx.send(SftpWorkerEvent::JobFailed {
                            job_id,
                            error: err.to_string(),
                            cancelled: was_cancelled,
                        });
                    }
                }
            }
            SftpWorkerCmd::PrepareEdit { remote_path } => match client.stat(&remote_path).await {
                Ok(meta) if meta.is_dir() => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(t!("tui.sftp_cannot_edit_dir")));
                }
                Ok(meta) if meta.len() > MAX_EDIT_FILE_BYTES => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(t!(
                        "tui.sftp_file_too_large",
                        "size",
                        format_byte_size(meta.len())
                    )));
                }
                Ok(_) => {
                    let tmp = crate::tui::sftp::model::remote_edit_temp_path(&remote_path);
                    let mut noop = |_, _| {};
                    let never = AtomicBool::new(false);
                    match client
                        .download_file_with_progress(&remote_path, &tmp, &never, &mut noop)
                        .await
                    {
                        Ok(_) => {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ =
                                    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
                            }
                            match fs::read(&tmp) {
                                Ok(original_bytes) => {
                                    let _ = ev_tx.send(SftpWorkerEvent::ReadyToEdit {
                                        remote_path,
                                        local_temp_path: tmp,
                                        original_bytes,
                                    });
                                }
                                Err(err) => {
                                    let _ = fs::remove_file(&tmp);
                                    let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                                }
                            }
                        }
                        Err(err) => {
                            let _ = fs::remove_file(&tmp);
                            let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                        }
                    }
                }
                Err(err) => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                }
            },
            SftpWorkerCmd::UploadEdited {
                local_temp_path,
                remote_path,
            } => {
                let mut noop = |_, _| {};
                let never = AtomicBool::new(false);
                let res = client
                    .upload_file_with_progress(&local_temp_path, &remote_path, &never, &mut noop)
                    .await;
                match res {
                    Ok(_) => {
                        let _ = fs::remove_file(&local_temp_path);
                        let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                            message: t!("tui.sftp_uploaded_edit", "remote_path", remote_path),
                            refresh_remote: true,
                        });
                    }
                    Err(err) => {
                        let _ = ev_tx.send(SftpWorkerEvent::Error(t!(
                            "tui.sftp_edit_kept",
                            "err",
                            err.to_string(),
                            "path",
                            local_temp_path.display().to_string()
                        )));
                    }
                }
            }
            SftpWorkerCmd::MkdirRemote(path) => match client.mkdir_p(&path).await {
                Ok(()) => {
                    let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                        message: t!("tui.sftp_remote_dir_created", "path", path),
                        refresh_remote: true,
                    });
                }
                Err(err) => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                }
            },
            SftpWorkerCmd::RenameRemote { old, new } => match client.rename(&old, &new).await {
                Ok(()) => {
                    let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                        message: t!("tui.sftp_remote_renamed", "new", new),
                        refresh_remote: true,
                    });
                }
                Err(err) => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                }
            },
            SftpWorkerCmd::DeleteRemote(paths) => {
                let mut count = 0usize;
                let mut failed = None;
                for p in paths {
                    match client.remove_recursive(&p).await {
                        Ok(()) => count += 1,
                        Err(err) => {
                            failed = Some(err.to_string());
                            break;
                        }
                    }
                }
                if let Some(err) = failed {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err));
                } else {
                    let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                        message: t!("tui.sftp_remote_deleted", "count", count.to_string()),
                        refresh_remote: true,
                    });
                }
            }
            SftpWorkerCmd::ChmodRemote { path, mode } => match client.chmod(&path, mode).await {
                Ok(()) => {
                    let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                        message: t!(
                            "tui.sftp_remote_chmod",
                            "path",
                            path,
                            "mode",
                            format!("{:03o}", mode & 0o7777)
                        ),
                        refresh_remote: true,
                    });
                }
                Err(err) => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                }
            },
        }
    }
    let _ = client.close().await;
}
