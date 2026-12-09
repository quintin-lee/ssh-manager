use crate::config::model::{ConfigFile, Node};
use crate::config::secret::expand_tilde;
use crate::error::AppError;
use crate::ssh::sftp::{
    format_byte_size, format_permissions, remote_join, remote_parent, sanitize_relative_component,
    SftpClient, SftpEntry, TransferProgress,
};
use crate::ssh::ConnectOptions;
use crate::tui::input::TextInput;
use crate::tui::render::{
    centered_rect_bounded, keycap_spans, modal_block, pad_to_display_width, text_with_cursor_spans,
    truncate_display_width, AppView,
};
use crate::tui::session::SftpReqTx;
use crate::tui::theme::ThemePalette;
use crate::tui::{AuthPromptRequest, TuiPrompter};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Gauge, List, ListItem, Padding, Paragraph,
};
use ratatui::Frame;
use std::cmp::Ordering as CmpOrdering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use unicode_width::UnicodeWidthStr;

const MAX_EDIT_FILE_BYTES: u64 = 5 * 1024 * 1024;
static EDIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
    SyncUp,
    SyncDown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferJobStatus {
    Queued,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct TransferJob {
    pub id: usize,
    pub direction: TransferDirection,
    pub label: String,
    pub status: TransferJobStatus,
    pub current_file: String,
    pub file_bytes: u64,
    pub file_total: u64,
    pub total_files: usize,
    pub completed_files: usize,
    pub bytes_transferred: u64,
    pub started_at: Option<Instant>,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub resume: bool,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRemoteEdit {
    pub remote_path: String,
    pub local_temp_path: PathBuf,
    pub original_bytes: Vec<u8>,
}

pub fn format_eta_secs(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h{m:02}m")
    } else {
        let m = secs / 60;
        let s = secs % 60;
        format!("{m:02}:{s:02}")
    }
}

fn remote_edit_temp_path(remote_path: &str) -> PathBuf {
    let base = remote_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("remote.txt");
    let safe: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let seq = EDIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("sshm-edit-{}-{seq}-{safe}", std::process::id()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SftpPane {
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SftpPromptMode {
    Mkdir,
    Rename { old_name: String },
    Chmod { target: String },
    GotoPath,
    ConfirmDelete { targets: Vec<String> },
}

#[derive(Debug, Clone)]
pub struct SftpPromptState {
    pub pane: SftpPane,
    pub mode: SftpPromptMode,
    pub input: TextInput,
    pub history_idx: Option<usize>,
}

impl SftpPromptState {
    pub fn new(pane: SftpPane, mode: SftpPromptMode, input: TextInput) -> Self {
        Self {
            pane,
            mode,
            input,
            history_idx: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub permissions: u32,
}

impl From<SftpEntry> for FileItem {
    fn from(value: SftpEntry) -> Self {
        Self {
            name: value.name,
            is_dir: value.is_dir,
            is_symlink: value.is_symlink,
            size: value.size,
            permissions: value.permissions,
        }
    }
}

#[derive(Debug)]
pub enum SftpWorkerCmd {
    ListRemote(String),
    Upload {
        job_id: usize,
        items: Vec<(PathBuf, String)>,
        resume: bool,
    },
    Download {
        job_id: usize,
        items: Vec<(String, PathBuf)>,
        resume: bool,
    },
    SyncUpload {
        job_id: usize,
        local_dir: PathBuf,
        remote_dir: String,
        resume: bool,
    },
    SyncDownload {
        job_id: usize,
        remote_dir: String,
        local_dir: PathBuf,
        resume: bool,
    },
    PrepareEdit {
        remote_path: String,
    },
    UploadEdited {
        local_temp_path: PathBuf,
        remote_path: String,
    },
    MkdirRemote(String),
    RenameRemote {
        old: String,
        new: String,
    },
    DeleteRemote(Vec<String>),
    ChmodRemote {
        path: String,
        mode: u32,
    },
    Close,
}

#[derive(Debug)]
pub enum SftpWorkerEvent {
    Connected {
        cwd: String,
        entries: Vec<FileItem>,
        reused_tab: bool,
    },
    RemoteDir {
        cwd: String,
        entries: Vec<FileItem>,
    },
    JobStarted {
        job_id: usize,
    },
    JobProgress {
        job_id: usize,
        progress: TransferProgress,
        bytes_transferred: u64,
    },
    JobDone {
        job_id: usize,
        summary: String,
    },
    JobFailed {
        job_id: usize,
        error: String,
        cancelled: bool,
    },
    ReadyToEdit {
        remote_path: String,
        local_temp_path: PathBuf,
        original_bytes: Vec<u8>,
    },
    Progress(TransferProgress),
    TransferDone {
        summary: String,
    },
    OpDone {
        message: String,
        refresh_remote: bool,
    },
    Error(String),
}

pub struct SftpModalState {
    pub node_name: String,
    pub node_addr: String,
    pub reused_tab: bool,
    pub connecting: bool,
    pub focus: SftpPane,
    pub local_dir: PathBuf,
    pub local_prev_dir: Option<PathBuf>,
    pub local_dir_history: Vec<String>,
    pub local_entries: Vec<FileItem>,
    pub local_cursor: usize,
    pub local_selected: HashSet<String>,
    pub remote_cwd: String,
    pub remote_home: String,
    pub remote_prev_dir: Option<String>,
    pub remote_dir_history: Vec<String>,
    pub remote_entries: Vec<FileItem>,
    pub remote_cursor: usize,
    pub remote_selected: HashSet<String>,
    pub pending_local_focus: Option<String>,
    pub pending_remote_focus: Option<String>,
    pub last_mouse_click: Option<(SftpPane, usize, Instant)>,
    pub show_hidden: bool,
    pub filter: TextInput,
    pub searching: bool,
    pub prompt: Option<SftpPromptState>,
    pub progress: Option<TransferProgress>,
    pub jobs: Vec<TransferJob>,
    next_job_id: usize,
    pub pending_edit: Option<PendingRemoteEdit>,
    pub status_line: Option<String>,
    pub cancel_flag: Arc<AtomicBool>,
    pub cmd_tx: Option<mpsc::UnboundedSender<SftpWorkerCmd>>,
    pub event_rx: Option<mpsc::UnboundedReceiver<SftpWorkerEvent>>,
    pub worker_abort: Option<tokio::task::AbortHandle>,
}

impl SftpModalState {
    /// Build an initial SFTP state with loaded local entries (used by both runtime and unit tests).
    pub fn new_offline(node: &Node, local_dir: PathBuf, reused_tab: bool) -> Self {
        let local_entries = read_local_dir(&local_dir).unwrap_or_default();
        let mut local_hist = Vec::new();
        record_dir_history(&mut local_hist, local_dir.display().to_string());
        Self {
            node_name: node.name.clone(),
            node_addr: format!("{}:{}", node.host, node.port),
            reused_tab,
            connecting: true,
            focus: SftpPane::Local,
            local_dir,
            local_prev_dir: None,
            local_dir_history: local_hist,
            local_entries,
            local_cursor: 0,
            local_selected: HashSet::new(),
            remote_cwd: "/".to_string(),
            remote_home: "/".to_string(),
            remote_prev_dir: None,
            remote_dir_history: Vec::new(),
            remote_entries: Vec::new(),
            remote_cursor: 0,
            remote_selected: HashSet::new(),
            pending_local_focus: None,
            pending_remote_focus: None,
            last_mouse_click: None,
            show_hidden: false,
            filter: TextInput::default(),
            searching: false,
            prompt: None,
            progress: None,
            jobs: Vec::new(),
            next_job_id: 1,
            pending_edit: None,
            status_line: Some("正在初始化 SFTP 会话...".to_string()),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cmd_tx: None,
            event_rx: None,
            worker_abort: None,
        }
    }

    pub fn has_active_job(&self) -> bool {
        self.progress.is_some()
            || self.jobs.iter().any(|j| {
                matches!(
                    j.status,
                    TransferJobStatus::Running | TransferJobStatus::Queued
                )
            })
    }

    pub fn active_job(&self) -> Option<&TransferJob> {
        self.jobs
            .iter()
            .find(|j| matches!(j.status, TransferJobStatus::Running))
    }

    pub fn queued_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.status, TransferJobStatus::Queued))
            .count()
    }

    pub fn take_pending_edit(&mut self) -> Option<PendingRemoteEdit> {
        self.pending_edit.take()
    }

    /// Switch the local pane directory, recording previous dir/history and optional cursor focus.
    pub fn navigate_local(&mut self, target: PathBuf, focus_child: Option<String>) {
        let canonical = target.canonicalize().unwrap_or(target);
        if canonical != self.local_dir {
            self.local_prev_dir = Some(self.local_dir.clone());
            self.local_dir = canonical.clone();
            record_dir_history(&mut self.local_dir_history, canonical.display().to_string());
        }
        self.local_selected.clear();
        self.local_cursor = 0;
        self.pending_local_focus = focus_child;
        self.reload_local();
        if let Some(child) = self.pending_local_focus.take() {
            if let Some(idx) = self
                .visible_entries(SftpPane::Local)
                .iter()
                .position(|e| e.name == child)
            {
                self.local_cursor = idx;
            }
        }
    }

    /// Request remote directory listing and preserve `focus_child` for cursor restoration.
    pub fn navigate_remote(&mut self, target: String, focus_child: Option<String>) {
        self.pending_remote_focus = focus_child;
        self.send_cmd(SftpWorkerCmd::ListRemote(target));
    }

    pub fn allocate_job(
        &mut self,
        direction: TransferDirection,
        label: String,
        resume: bool,
    ) -> usize {
        let id = self.next_job_id;
        self.next_job_id += 1;
        self.jobs.push(TransferJob {
            id,
            direction,
            label,
            status: TransferJobStatus::Queued,
            current_file: String::new(),
            file_bytes: 0,
            file_total: 0,
            total_files: 0,
            completed_files: 0,
            bytes_transferred: 0,
            started_at: None,
            speed_bps: 0,
            eta_secs: None,
            resume,
            summary: None,
        });
        if self.jobs.len() > 20 {
            let drain = self.jobs.len() - 20;
            self.jobs.drain(0..drain);
        }
        id
    }

    pub fn reload_local(&mut self) {
        match read_local_dir(&self.local_dir) {
            Ok(entries) => {
                self.local_entries = entries;
                self.local_selected
                    .retain(|n| self.local_entries.iter().any(|e| &e.name == n));
                let len =
                    filtered_items(&self.local_entries, self.show_hidden, self.filter.as_str())
                        .len();
                if len == 0 {
                    self.local_cursor = 0;
                } else {
                    self.local_cursor = self.local_cursor.min(len - 1);
                }
            }
            Err(err) => {
                self.status_line = Some(format!("读取本地目录失败: {err}"));
            }
        }
    }

    pub fn visible_entries(&self, pane: SftpPane) -> Vec<&FileItem> {
        match pane {
            SftpPane::Local => {
                filtered_items(&self.local_entries, self.show_hidden, self.filter.as_str())
            }
            SftpPane::Remote => {
                filtered_items(&self.remote_entries, self.show_hidden, self.filter.as_str())
            }
        }
    }

    pub fn cursor_mut(&mut self, pane: SftpPane) -> &mut usize {
        match pane {
            SftpPane::Local => &mut self.local_cursor,
            SftpPane::Remote => &mut self.remote_cursor,
        }
    }

    pub fn selected_mut(&mut self, pane: SftpPane) -> &mut HashSet<String> {
        match pane {
            SftpPane::Local => &mut self.local_selected,
            SftpPane::Remote => &mut self.remote_selected,
        }
    }

    pub fn send_cmd(&self, cmd: SftpWorkerCmd) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    pub fn shutdown(&mut self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(SftpWorkerCmd::Close);
        }
        if let Some(abort) = self.worker_abort.take() {
            abort.abort();
        }
    }

    /// Drain pending background SFTP worker events and apply them to UI state.
    pub fn poll_events(&mut self, toast_message: &mut Option<String>) {
        let mut events = Vec::new();
        if let Some(rx) = self.event_rx.as_mut() {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        for ev in events {
            match ev {
                SftpWorkerEvent::Connected {
                    cwd,
                    entries,
                    reused_tab,
                } => {
                    self.connecting = false;
                    self.reused_tab = reused_tab;
                    self.remote_cwd = cwd.clone();
                    self.remote_home = cwd.clone();
                    record_dir_history(&mut self.remote_dir_history, cwd);
                    self.remote_entries = entries;
                    self.remote_cursor = 0;
                    self.remote_selected.clear();
                    self.status_line = Some(if reused_tab {
                        "已复用活跃终端 SSH 连接打开 SFTP".to_string()
                    } else {
                        "已连接 SFTP 会话".to_string()
                    });
                }
                SftpWorkerEvent::RemoteDir { cwd, entries } => {
                    if cwd != self.remote_cwd {
                        self.remote_prev_dir = Some(self.remote_cwd.clone());
                        self.remote_cwd = cwd.clone();
                        record_dir_history(&mut self.remote_dir_history, cwd);
                    }
                    self.remote_entries = entries;
                    self.remote_selected.clear();
                    if let Some(child) = self.pending_remote_focus.take() {
                        if let Some(pos) = self
                            .visible_entries(SftpPane::Remote)
                            .iter()
                            .position(|e| e.name == child)
                        {
                            self.remote_cursor = pos;
                            continue;
                        }
                    }
                    let len = self.visible_entries(SftpPane::Remote).len();
                    self.remote_cursor = if len == 0 {
                        0
                    } else {
                        self.remote_cursor.min(len - 1)
                    };
                }
                SftpWorkerEvent::JobStarted { job_id } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.status = TransferJobStatus::Running;
                        job.started_at = Some(Instant::now());
                    }
                }
                SftpWorkerEvent::JobProgress {
                    job_id,
                    progress,
                    bytes_transferred,
                } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        let start = job.started_at.get_or_insert_with(Instant::now);
                        let elapsed = start.elapsed().as_secs_f64().max(0.05);
                        let speed = (bytes_transferred as f64 / elapsed) as u64;
                        let rem = progress.file_total.saturating_sub(progress.file_bytes);
                        job.speed_bps = speed;
                        job.eta_secs = rem.checked_div(speed);
                        job.current_file = progress.current_file.clone();
                        job.file_bytes = progress.file_bytes;
                        job.file_total = progress.file_total;
                        job.total_files = progress.total_files;
                        job.completed_files = progress.completed_files;
                        job.bytes_transferred = bytes_transferred;
                    }
                    self.progress = Some(progress);
                }
                SftpWorkerEvent::JobDone { job_id, summary } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.status = TransferJobStatus::Done;
                        job.summary = Some(summary.clone());
                    }
                    self.progress = None;
                    self.cancel_flag.store(false, Ordering::Relaxed);
                    self.reload_local();
                    self.local_selected.clear();
                    self.remote_selected.clear();
                    let cwd = self.remote_cwd.clone();
                    self.send_cmd(SftpWorkerCmd::ListRemote(cwd));
                    self.status_line = Some(summary.clone());
                    *toast_message = Some(summary);
                }
                SftpWorkerEvent::JobFailed {
                    job_id,
                    error,
                    cancelled,
                } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.status = if cancelled {
                            TransferJobStatus::Cancelled
                        } else {
                            TransferJobStatus::Failed(error.clone())
                        };
                    }
                    self.progress = None;
                    self.cancel_flag.store(false, Ordering::Relaxed);
                    self.reload_local();
                    let cwd = self.remote_cwd.clone();
                    self.send_cmd(SftpWorkerCmd::ListRemote(cwd));
                    let msg = if cancelled {
                        "已取消传输任务".to_string()
                    } else {
                        format!("传输失败: {error}")
                    };
                    self.status_line = Some(msg.clone());
                    *toast_message = Some(msg);
                }
                SftpWorkerEvent::ReadyToEdit {
                    remote_path,
                    local_temp_path,
                    original_bytes,
                } => {
                    self.pending_edit = Some(PendingRemoteEdit {
                        remote_path,
                        local_temp_path,
                        original_bytes,
                    });
                }
                SftpWorkerEvent::Progress(p) => {
                    self.progress = Some(p);
                }
                SftpWorkerEvent::TransferDone { summary } => {
                    self.progress = None;
                    self.cancel_flag.store(false, Ordering::Relaxed);
                    self.reload_local();
                    self.local_selected.clear();
                    self.remote_selected.clear();
                    let cwd = self.remote_cwd.clone();
                    self.send_cmd(SftpWorkerCmd::ListRemote(cwd));
                    self.status_line = Some(summary.clone());
                    *toast_message = Some(summary);
                }
                SftpWorkerEvent::OpDone {
                    message,
                    refresh_remote,
                } => {
                    self.status_line = Some(message);
                    if refresh_remote {
                        let cwd = self.remote_cwd.clone();
                        self.send_cmd(SftpWorkerCmd::ListRemote(cwd));
                    } else {
                        self.reload_local();
                    }
                }
                SftpWorkerEvent::Error(err) => {
                    self.connecting = false;
                    self.progress = None;
                    self.cancel_flag.store(false, Ordering::Relaxed);
                    let msg = format!("SFTP 错误: {err}");
                    self.status_line = Some(msg.clone());
                    *toast_message = Some(msg);
                }
            }
        }
    }
}

/// Read local directory entries sorted with directories first, excluding symlinks' broken targets safely.
pub fn read_local_dir(dir: &Path) -> Result<Vec<FileItem>, AppError> {
    let mut items = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = entry
            .metadata()
            .or_else(|_| fs::symlink_metadata(entry.path()))?;
        let file_type = entry.file_type().ok();
        let is_symlink = file_type.is_some_and(|ft| ft.is_symlink());
        let is_dir = meta.is_dir();
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o777
        };
        #[cfg(not(unix))]
        let permissions = if meta.permissions().readonly() {
            0o444
        } else {
            0o644
        };
        items.push(FileItem {
            name,
            is_dir,
            is_symlink,
            size: if is_dir { 0 } else { meta.len() },
            permissions,
        });
    }
    items.sort_by(|a, b| match b.is_dir.cmp(&a.is_dir) {
        CmpOrdering::Equal => a
            .name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name)),
        other => other,
    });
    Ok(items)
}

pub fn filtered_items<'a>(
    entries: &'a [FileItem],
    show_hidden: bool,
    query: &str,
) -> Vec<&'a FileItem> {
    let q = query.trim().to_ascii_lowercase();
    entries
        .iter()
        .filter(|e| {
            (show_hidden || !e.name.starts_with('.'))
                && (q.is_empty() || e.name.to_ascii_lowercase().contains(&q))
        })
        .collect()
}

/// Open SFTP by reusing an active terminal tab's SSH handle (zero re-auth).
pub fn spawn_sftp_worker_from_tab(
    rt: &tokio::runtime::Runtime,
    node: Node,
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
            let _ = ev_tx.send(SftpWorkerEvent::Error("活跃会话通道已关闭".to_string()));
            return;
        }
        let client = match reply_rx.await {
            Ok(Ok(c)) => c,
            Ok(Err(err)) => {
                let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                return;
            }
            Err(_) => {
                let _ = ev_tx.send(SftpWorkerEvent::Error("SFTP 通道请求被中断".to_string()));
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
    cfg: &ConfigFile,
    node: &Node,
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

async fn run_sftp_worker_loop(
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
                    let _ = ev_tx.send(SftpWorkerEvent::Error(format!(
                        "远程目录不存在或不是目录: {resolved}"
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
                let opts = crate::ssh::TransferOptions {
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
                        summary: format!(
                            "{}完成: {total_items} 项 ({total_files} 文件, {})",
                            if resume { "断点续传" } else { "上传" },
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
                let opts = crate::ssh::TransferOptions {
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
                        summary: format!(
                            "{}完成: {total_items} 项 ({total_files} 文件, {})",
                            if resume {
                                "断点续传下载"
                            } else {
                                "下载"
                            },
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
                            summary: format!(
                                "增量同步上传完成: 传输 {}, 跳过 {}, {}",
                                sync.transferred_files,
                                sync.skipped_files,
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
                            summary: format!(
                                "增量同步下载完成: 传输 {}, 跳过 {}, {}",
                                sync.transferred_files,
                                sync.skipped_files,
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
                    let _ = ev_tx.send(SftpWorkerEvent::Error("不能编辑目录".to_string()));
                }
                Ok(meta) if meta.len() > MAX_EDIT_FILE_BYTES => {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(format!(
                        "文件过大 ({} > 5MiB)，不支持内置快速编辑",
                        format_byte_size(meta.len())
                    )));
                }
                Ok(_) => {
                    let tmp = remote_edit_temp_path(&remote_path);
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
                let _ = fs::remove_file(&local_temp_path);
                match res {
                    Ok(_) => {
                        let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                            message: format!("已保存并回传远端文件: {remote_path}"),
                            refresh_remote: true,
                        });
                    }
                    Err(err) => {
                        let _ = ev_tx.send(SftpWorkerEvent::Error(err.to_string()));
                    }
                }
            }
            SftpWorkerCmd::MkdirRemote(path) => match client.mkdir_p(&path).await {
                Ok(()) => {
                    let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                        message: format!("已创建远程目录: {path}"),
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
                        message: format!("已重命名为: {new}"),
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
                        message: format!("已删除 {count} 个远程条目"),
                        refresh_remote: true,
                    });
                }
            }
            SftpWorkerCmd::ChmodRemote { path, mode } => match client.chmod(&path, mode).await {
                Ok(()) => {
                    let _ = ev_tx.send(SftpWorkerEvent::OpDone {
                        message: format!("已修改权限 {path} -> {:03o}", mode & 0o7777),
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

/// Handle key navigation, filtering, file management, and transfer triggers inside `AppView::Sftp`.
pub fn handle_sftp_key(
    key: KeyEvent,
    state: &mut SftpModalState,
    view: &mut AppView,
    status_message: &mut Option<String>,
) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if (ctrl && matches!(key.code, KeyCode::Char('c' | 'C')))
        || matches!(key.code, KeyCode::Char('X'))
    {
        if state.has_active_job() {
            state.cancel_flag.store(true, Ordering::Relaxed);
            state.status_line = Some("正在取消当前传输任务...".to_string());
        } else if ctrl {
            state.shutdown();
            *view = AppView::List;
        }
        return;
    }

    if ctrl && matches!(key.code, KeyCode::Char('r' | 'R')) {
        state.reload_local();
        let cwd = state.remote_cwd.clone();
        state.send_cmd(SftpWorkerCmd::ListRemote(cwd));
        state.status_line = Some("正在刷新双栏目录...".to_string());
        return;
    }

    if let Some(mut prompt) = state.prompt.take() {
        match key.code {
            KeyCode::Esc => {
                state.status_line = Some("已取消操作".to_string());
                return;
            }
            KeyCode::Enter => {
                execute_sftp_prompt(state, prompt, status_message);
                return;
            }
            KeyCode::Up if matches!(prompt.mode, SftpPromptMode::GotoPath) => {
                let hist = match prompt.pane {
                    SftpPane::Local => &state.local_dir_history,
                    SftpPane::Remote => &state.remote_dir_history,
                };
                if !hist.is_empty() {
                    let next = match prompt.history_idx {
                        None => 0,
                        Some(i) => (i + 1).min(hist.len() - 1),
                    };
                    prompt.history_idx = Some(next);
                    prompt.input.set(&hist[next]);
                }
                state.prompt = Some(prompt);
                return;
            }
            KeyCode::Down if matches!(prompt.mode, SftpPromptMode::GotoPath) => {
                let hist = match prompt.pane {
                    SftpPane::Local => &state.local_dir_history,
                    SftpPane::Remote => &state.remote_dir_history,
                };
                if let Some(i) = prompt.history_idx {
                    if i > 0 {
                        let prev = i - 1;
                        prompt.history_idx = Some(prev);
                        prompt.input.set(&hist[prev]);
                    } else {
                        prompt.history_idx = None;
                        let cur = match prompt.pane {
                            SftpPane::Local => state.local_dir.display().to_string(),
                            SftpPane::Remote => state.remote_cwd.clone(),
                        };
                        prompt.input.set(cur);
                    }
                }
                state.prompt = Some(prompt);
                return;
            }
            KeyCode::Tab if matches!(prompt.mode, SftpPromptMode::GotoPath) => {
                if let Some(completed) =
                    complete_goto_path(prompt.pane, prompt.input.as_str(), state)
                {
                    prompt.input.set(completed);
                }
                state.prompt = Some(prompt);
                return;
            }
            _ => {
                if let SftpPromptMode::ConfirmDelete { .. } = prompt.mode {
                    if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                        prompt.input.set("yes");
                        execute_sftp_prompt(state, prompt, status_message);
                        return;
                    }
                    if matches!(key.code, KeyCode::Char('n' | 'N')) {
                        state.status_line = Some("已取消删除".to_string());
                        return;
                    }
                } else if prompt.input.handle_edit_key(key) {
                    prompt.history_idx = None;
                }
                state.prompt = Some(prompt);
                return;
            }
        }
    }

    if state.searching {
        let len = state.visible_entries(state.focus).len();
        match key.code {
            KeyCode::Esc => {
                if !state.filter.is_empty() {
                    state.filter.clear();
                    *state.cursor_mut(state.focus) = 0;
                } else {
                    state.searching = false;
                }
            }
            KeyCode::Enter => {
                state.searching = false;
            }
            KeyCode::Up if len > 0 => {
                let c = state.cursor_mut(state.focus);
                *c = if *c == 0 { len - 1 } else { *c - 1 };
            }
            KeyCode::Down if len > 0 => {
                let c = state.cursor_mut(state.focus);
                *c = (*c + 1) % len;
            }
            _ => {
                if state.filter.handle_edit_key(key) {
                    self_reset_cursors(state);
                }
            }
        }
        return;
    }

    let focus = state.focus;
    let vis_len = state.visible_entries(focus).len();
    let current_item = state
        .visible_entries(focus)
        .get(match focus {
            SftpPane::Local => state.local_cursor,
            SftpPane::Remote => state.remote_cursor,
        })
        .cloned()
        .cloned();

    match key.code {
        KeyCode::Esc => {
            if !state.filter.is_empty() {
                state.filter.clear();
                self_reset_cursors(state);
            } else if state.has_active_job() {
                state.cancel_flag.store(true, Ordering::Relaxed);
                state.status_line = Some("正在取消当前传输任务...".to_string());
            } else {
                state.shutdown();
                *view = AppView::List;
            }
        }
        KeyCode::Char('q' | 'Q') => {
            if !state.filter.is_empty() {
                state.filter.clear();
                self_reset_cursors(state);
            } else {
                state.shutdown();
                *view = AppView::List;
            }
        }
        KeyCode::Tab => {
            state.focus = match state.focus {
                SftpPane::Local => SftpPane::Remote,
                SftpPane::Remote => SftpPane::Local,
            };
        }
        KeyCode::Left => {
            state.focus = SftpPane::Local;
        }
        KeyCode::Right => {
            state.focus = SftpPane::Remote;
        }
        KeyCode::Up | KeyCode::Char('k') if vis_len > 0 => {
            let c = state.cursor_mut(focus);
            *c = if *c == 0 { vis_len - 1 } else { *c - 1 };
        }
        KeyCode::Down | KeyCode::Char('j') if vis_len > 0 => {
            let c = state.cursor_mut(focus);
            *c = (*c + 1) % vis_len;
        }
        KeyCode::PageUp if vis_len > 0 => {
            let c = state.cursor_mut(focus);
            *c = c.saturating_sub(10);
        }
        KeyCode::PageDown if vis_len > 0 => {
            let c = state.cursor_mut(focus);
            *c = (*c + 10).min(vis_len - 1);
        }
        KeyCode::Home => {
            *state.cursor_mut(focus) = 0;
        }
        KeyCode::End if vis_len > 0 => {
            *state.cursor_mut(focus) = vis_len - 1;
        }
        KeyCode::Char('.') => {
            state.show_hidden = !state.show_hidden;
            clamp_pane_cursors(state);
        }
        KeyCode::Char('/') => {
            state.searching = true;
        }
        KeyCode::Char(' ') => {
            if let Some(item) = current_item {
                let sel = state.selected_mut(focus);
                if !sel.remove(&item.name) {
                    sel.insert(item.name);
                }
                if vis_len > 0 {
                    let c = state.cursor_mut(focus);
                    *c = (*c + 1).min(vis_len - 1);
                }
            }
        }
        KeyCode::Enter | KeyCode::Char('l') => {
            if let Some(item) = current_item {
                enter_sftp_item(state, focus, &item);
            }
        }
        KeyCode::Backspace | KeyCode::Char('h') => {
            navigate_parent_dir(state, focus);
        }
        KeyCode::Char('~') => {
            navigate_home_dir(state, focus);
        }
        KeyCode::Char('-') => {
            navigate_prev_dir(state, focus);
        }
        KeyCode::Char('R') => {
            trigger_pane_transfer(state, true, status_message);
        }
        KeyCode::Char('S') => {
            trigger_sync_transfer(state, status_message);
        }
        KeyCode::Char('e' | 'E') => {
            if focus != SftpPane::Remote {
                state.status_line = Some("快捷编辑 (e) 请先切换至右侧远程文件栏".to_string());
            } else if let Some(item) = current_item {
                if item.is_dir {
                    state.status_line = Some("无法直接编辑目录".to_string());
                } else if item.size > MAX_EDIT_FILE_BYTES {
                    state.status_line = Some(format!(
                        "文件过大 ({} > 5MiB)，不支持内置编辑",
                        format_byte_size(item.size)
                    ));
                } else {
                    let remote_path = remote_join(&state.remote_cwd, &item.name);
                    state.status_line = Some(format!("正在下载以编辑: {remote_path}..."));
                    state.send_cmd(SftpWorkerCmd::PrepareEdit { remote_path });
                }
            }
        }
        KeyCode::Char('u' | 'U') | KeyCode::F(5) => {
            trigger_pane_transfer(state, false, status_message);
        }
        KeyCode::Char('n' | 'N') => {
            state.prompt = Some(SftpPromptState::new(
                focus,
                SftpPromptMode::Mkdir,
                TextInput::default(),
            ));
        }
        KeyCode::Char('r') => {
            if let Some(item) = current_item {
                state.prompt = Some(SftpPromptState::new(
                    focus,
                    SftpPromptMode::Rename {
                        old_name: item.name.clone(),
                    },
                    TextInput::new(&item.name),
                ));
            }
        }
        KeyCode::Char('c' | 'C') => {
            if focus == SftpPane::Remote {
                if let Some(item) = current_item {
                    let initial = if item.permissions & 0o777 != 0 {
                        format!("{:03o}", item.permissions & 0o777)
                    } else {
                        "644".to_string()
                    };
                    state.prompt = Some(SftpPromptState::new(
                        SftpPane::Remote,
                        SftpPromptMode::Chmod { target: item.name },
                        TextInput::new(initial),
                    ));
                }
            } else {
                state.status_line = Some("权限修改 (c) 仅作用于右侧远程目录".to_string());
            }
        }
        KeyCode::Char('g' | 'G') => {
            open_goto_path_prompt(state, focus);
        }
        KeyCode::Char('d' | 'D') => {
            let targets = collect_target_names(state, focus);
            if !targets.is_empty() {
                state.prompt = Some(SftpPromptState::new(
                    focus,
                    SftpPromptMode::ConfirmDelete { targets },
                    TextInput::default(),
                ));
            }
        }
        _ => {}
    }
}

fn self_reset_cursors(state: &mut SftpModalState) {
    state.local_cursor = 0;
    state.remote_cursor = 0;
}

fn clamp_pane_cursors(state: &mut SftpModalState) {
    let l_len = state.visible_entries(SftpPane::Local).len();
    let r_len = state.visible_entries(SftpPane::Remote).len();
    state.local_cursor = if l_len == 0 {
        0
    } else {
        state.local_cursor.min(l_len - 1)
    };
    state.remote_cursor = if r_len == 0 {
        0
    } else {
        state.remote_cursor.min(r_len - 1)
    };
}

fn collect_target_names(state: &SftpModalState, pane: SftpPane) -> Vec<String> {
    let sel = match pane {
        SftpPane::Local => &state.local_selected,
        SftpPane::Remote => &state.remote_selected,
    };
    if !sel.is_empty() {
        let mut names: Vec<String> = sel.iter().cloned().collect();
        names.sort();
        return names;
    }
    let idx = match pane {
        SftpPane::Local => state.local_cursor,
        SftpPane::Remote => state.remote_cursor,
    };
    state
        .visible_entries(pane)
        .get(idx)
        .map(|item| vec![item.name.clone()])
        .unwrap_or_default()
}

fn trigger_pane_transfer(
    state: &mut SftpModalState,
    resume: bool,
    status_message: &mut Option<String>,
) {
    if state.connecting {
        state.status_line = Some("SFTP 仍在连接中，请稍候...".to_string());
        return;
    }
    let targets = collect_target_names(state, state.focus);
    if targets.is_empty() {
        state.status_line = Some("当前目录无可选传输条目".to_string());
        return;
    }
    match state.focus {
        SftpPane::Local => {
            let pairs: Vec<(PathBuf, String)> = targets
                .into_iter()
                .map(|name| {
                    let lpath = state.local_dir.join(&name);
                    let rpath = remote_join(&state.remote_cwd, &name);
                    (lpath, rpath)
                })
                .collect();
            let count = pairs.len();
            let label = pairs
                .first()
                .and_then(|(p, _)| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("upload")
                .to_string();
            let job_id = state.allocate_job(TransferDirection::Upload, label, resume);
            state.send_cmd(SftpWorkerCmd::Upload {
                job_id,
                items: pairs,
                resume,
            });
            let verb = if resume { "续传上传" } else { "上传" };
            let msg = format!("已加入传输队列: {verb} {count} 项 (队列 #{job_id})");
            state.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
        SftpPane::Remote => {
            let mut pairs = Vec::with_capacity(targets.len());
            for name in targets {
                match sanitize_relative_component(&name) {
                    Ok(safe) => {
                        let rpath = remote_join(&state.remote_cwd, safe);
                        let lpath = state.local_dir.join(safe);
                        pairs.push((rpath, lpath));
                    }
                    Err(err) => {
                        state.status_line = Some(err.to_string());
                        return;
                    }
                }
            }
            let count = pairs.len();
            let label = pairs
                .first()
                .and_then(|(_, lp)| lp.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("download")
                .to_string();
            let job_id = state.allocate_job(TransferDirection::Download, label, resume);
            state.send_cmd(SftpWorkerCmd::Download {
                job_id,
                items: pairs,
                resume,
            });
            let verb = if resume { "续传下载" } else { "下载" };
            let msg = format!("已加入传输队列: {verb} {count} 项 (队列 #{job_id})");
            state.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
    }
}

fn trigger_sync_transfer(state: &mut SftpModalState, status_message: &mut Option<String>) {
    if state.connecting {
        state.status_line = Some("SFTP 仍在连接中，请稍候...".to_string());
        return;
    }
    match state.focus {
        SftpPane::Local => {
            let local_dir = state.local_dir.clone();
            let remote_dir = state.remote_cwd.clone();
            let label = format!("同步上传 → {remote_dir}");
            let job_id = state.allocate_job(TransferDirection::SyncUp, label, true);
            state.send_cmd(SftpWorkerCmd::SyncUpload {
                job_id,
                local_dir,
                remote_dir,
                resume: true,
            });
            let msg = format!("已加入增量同步上传队列 (队列 #{job_id})");
            state.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
        SftpPane::Remote => {
            let remote_dir = state.remote_cwd.clone();
            let local_dir = state.local_dir.clone();
            let label = format!("同步下载 ← {remote_dir}");
            let job_id = state.allocate_job(TransferDirection::SyncDown, label, true);
            state.send_cmd(SftpWorkerCmd::SyncDownload {
                job_id,
                remote_dir,
                local_dir,
                resume: true,
            });
            let msg = format!("已加入增量同步下载队列 (队列 #{job_id})");
            state.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
    }
}

fn execute_sftp_prompt(
    state: &mut SftpModalState,
    prompt: SftpPromptState,
    status_message: &mut Option<String>,
) {
    let val = prompt.input.as_str().trim().to_string();
    match prompt.mode {
        SftpPromptMode::Mkdir => {
            if val.is_empty() {
                state.status_line = Some("目录名不能为空".to_string());
                return;
            }
            match prompt.pane {
                SftpPane::Local => {
                    let target = state.local_dir.join(&val);
                    match fs::create_dir_all(&target) {
                        Ok(()) => {
                            state.reload_local();
                            state.status_line = Some(format!("已创建本地目录: {val}"));
                        }
                        Err(err) => {
                            state.status_line = Some(format!("创建本地目录失败: {err}"));
                        }
                    }
                }
                SftpPane::Remote => {
                    let target = if val.starts_with('/') {
                        val
                    } else {
                        remote_join(&state.remote_cwd, &val)
                    };
                    state.send_cmd(SftpWorkerCmd::MkdirRemote(target));
                }
            }
        }
        SftpPromptMode::Rename { old_name } => {
            if val.is_empty() || val == old_name {
                return;
            }
            match prompt.pane {
                SftpPane::Local => {
                    let old_p = state.local_dir.join(&old_name);
                    let new_p = state.local_dir.join(&val);
                    match fs::rename(&old_p, &new_p) {
                        Ok(()) => {
                            state.reload_local();
                            state.status_line = Some(format!("已重命名为: {val}"));
                        }
                        Err(err) => {
                            state.status_line = Some(format!("重命名失败: {err}"));
                        }
                    }
                }
                SftpPane::Remote => {
                    let old_p = remote_join(&state.remote_cwd, &old_name);
                    let new_p = if val.starts_with('/') {
                        val
                    } else {
                        remote_join(&state.remote_cwd, &val)
                    };
                    state.send_cmd(SftpWorkerCmd::RenameRemote {
                        old: old_p,
                        new: new_p,
                    });
                }
            }
        }
        SftpPromptMode::Chmod { target } => {
            let trimmed = val.trim_start_matches("0o");
            match u32::from_str_radix(trimmed, 8) {
                Ok(mode) if mode <= 0o7777 => {
                    let path = remote_join(&state.remote_cwd, &target);
                    state.send_cmd(SftpWorkerCmd::ChmodRemote { path, mode });
                }
                _ => {
                    state.status_line = Some(format!("无效八进制权限: '{val}' (示例: 755)"));
                }
            }
        }
        SftpPromptMode::GotoPath => {
            if val.is_empty() {
                return;
            }
            match prompt.pane {
                SftpPane::Local => {
                    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
                    match resolve_local_goto_path(
                        &val,
                        &state.local_dir,
                        state.local_prev_dir.as_deref(),
                        &home,
                    ) {
                        Ok(target) => state.navigate_local(target, None),
                        Err(err) => {
                            state.status_line = Some(err.clone());
                            *status_message = Some(err);
                        }
                    }
                }
                SftpPane::Remote => {
                    match resolve_remote_goto_path(
                        &val,
                        &state.remote_cwd,
                        state.remote_prev_dir.as_deref(),
                        &state.remote_home,
                    ) {
                        Ok(target) => state.navigate_remote(target, None),
                        Err(err) => {
                            state.status_line = Some(err.clone());
                            *status_message = Some(err);
                        }
                    }
                }
            }
        }
        SftpPromptMode::ConfirmDelete { targets } => {
            let confirm = val.to_ascii_lowercase();
            if confirm != "y" && confirm != "yes" {
                state.status_line = Some("请按 y 或输入 yes 确认删除".to_string());
                return;
            }
            match prompt.pane {
                SftpPane::Local => {
                    let mut removed = 0usize;
                    for name in targets {
                        let p = state.local_dir.join(&name);
                        let res = if p.is_dir() {
                            fs::remove_dir_all(&p)
                        } else {
                            fs::remove_file(&p)
                        };
                        match res {
                            Ok(()) => removed += 1,
                            Err(err) => {
                                state.status_line = Some(format!("删除本地条目失败: {err}"));
                                break;
                            }
                        }
                    }
                    state.local_selected.clear();
                    state.reload_local();
                    let msg = format!("已删除 {removed} 个本地条目");
                    state.status_line = Some(msg.clone());
                    *status_message = Some(msg);
                }
                SftpPane::Remote => {
                    let paths: Vec<String> = targets
                        .into_iter()
                        .map(|n| remote_join(&state.remote_cwd, &n))
                        .collect();
                    state.send_cmd(SftpWorkerCmd::DeleteRemote(paths));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SftpNavAction {
    Parent,
    Home,
    Back,
    Goto,
}

const SFTP_NAV_BTNS: [(&str, SftpNavAction); 4] = [
    ("[.. 上级]", SftpNavAction::Parent),
    ("[~ 家]", SftpNavAction::Home),
    ("[- 返回]", SftpNavAction::Back),
    ("[g 跳转]", SftpNavAction::Goto),
];

fn record_dir_history(hist: &mut Vec<String>, path: String) {
    if path.is_empty() {
        return;
    }
    hist.retain(|p| p != &path);
    hist.insert(0, path);
    if hist.len() > 20 {
        hist.truncate(20);
    }
}

pub fn resolve_local_goto_path(
    raw: &str,
    cur: &Path,
    prev: Option<&Path>,
    home: &Path,
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if trimmed == "-" {
        let p = prev.ok_or_else(|| "尚无上一个本地目录".to_string())?;
        return Ok(p.to_path_buf());
    }
    let candidate = if trimmed == "~" || trimmed.starts_with("~/") {
        expand_tilde(trimmed, home)
    } else {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            cur.join(p)
        }
    };
    if !candidate.is_dir() {
        return Err(format!("本地目录不存在: {}", candidate.display()));
    }
    Ok(candidate.canonicalize().unwrap_or(candidate))
}

fn normalize_remote_path(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

pub fn resolve_remote_goto_path(
    raw: &str,
    cur: &str,
    prev: Option<&str>,
    home: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if trimmed == "-" {
        return prev
            .map(str::to_string)
            .ok_or_else(|| "尚无上一个远程目录".to_string());
    }
    if trimmed == "~" {
        return Ok(home.to_string());
    }
    if trimmed == "." {
        return Ok(cur.to_string());
    }
    if trimmed == ".." {
        return Ok(remote_parent(cur));
    }
    let candidate = if let Some(rest) = trimmed.strip_prefix("~/") {
        remote_join(home, rest)
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        remote_join(cur, trimmed)
    };
    if candidate.starts_with('/') {
        Ok(normalize_remote_path(&candidate))
    } else {
        Ok(candidate)
    }
}

fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for item in &items[1..] {
        let mut matched = 0usize;
        for (a, b) in prefix.iter().zip(item.chars()) {
            if a == &b {
                matched += 1;
            } else {
                break;
            }
        }
        prefix.truncate(matched);
    }
    prefix.into_iter().collect()
}

pub fn complete_goto_path(pane: SftpPane, raw: &str, state: &SftpModalState) -> Option<String> {
    let trimmed = raw.trim_start();
    match pane {
        SftpPane::Local => {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            let (head_disp, tail_prefix) = match trimmed.rfind('/') {
                Some(pos) => (&trimmed[..=pos], &trimmed[pos + 1..]),
                None => ("", trimmed),
            };
            let dir_to_scan = if head_disp.is_empty() {
                state.local_dir.clone()
            } else if head_disp == "~/" {
                home.clone()
            } else if let Some(rest) = head_disp.strip_prefix("~/") {
                home.join(rest)
            } else if Path::new(head_disp).is_absolute() {
                PathBuf::from(head_disp)
            } else {
                state.local_dir.join(head_disp)
            };
            let rd = fs::read_dir(&dir_to_scan).ok()?;
            let mut matches: Vec<String> = rd
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    if (!tail_prefix.starts_with('.') && name.starts_with('.'))
                        || !name.starts_with(tail_prefix)
                    {
                        return None;
                    }
                    Some(name)
                })
                .collect();
            matches.sort();
            if matches.is_empty() {
                return None;
            }
            let suffix = if matches.len() == 1 {
                format!("{}/", matches[0])
            } else {
                longest_common_prefix(&matches)
            };
            let next = format!("{head_disp}{suffix}");
            (next != raw).then_some(next)
        }
        SftpPane::Remote => {
            let (head_disp, tail_prefix, in_cur_dir) = match trimmed.rfind('/') {
                Some(pos) => {
                    let dir_part = trimmed[..pos].trim_end_matches('/');
                    let normalized_head = if dir_part.is_empty() { "/" } else { dir_part };
                    (
                        &trimmed[..=pos],
                        &trimmed[pos + 1..],
                        normalized_head == state.remote_cwd.trim_end_matches('/'),
                    )
                }
                None => ("", trimmed, true),
            };
            if !in_cur_dir {
                return None;
            }
            let mut matches: Vec<String> = state
                .remote_entries
                .iter()
                .filter(|e| {
                    (e.is_dir || e.is_symlink)
                        && (tail_prefix.starts_with('.') || !e.name.starts_with('.'))
                        && e.name.starts_with(tail_prefix)
                })
                .map(|e| e.name.clone())
                .collect();
            matches.sort();
            if matches.is_empty() {
                return None;
            }
            let suffix = if matches.len() == 1 {
                format!("{}/", matches[0])
            } else {
                longest_common_prefix(&matches)
            };
            let next = format!("{head_disp}{suffix}");
            (next != raw).then_some(next)
        }
    }
}

fn enter_sftp_item(state: &mut SftpModalState, pane: SftpPane, item: &FileItem) {
    match pane {
        SftpPane::Local if item.is_dir => {
            let next = state.local_dir.join(&item.name);
            state.navigate_local(next, None);
        }
        SftpPane::Remote if item.is_dir || item.is_symlink => {
            let next = remote_join(&state.remote_cwd, &item.name);
            state.navigate_remote(next, None);
        }
        _ => {}
    }
}

fn navigate_parent_dir(state: &mut SftpModalState, pane: SftpPane) {
    match pane {
        SftpPane::Local => {
            let exited = state
                .local_dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_string);
            if let Some(parent) = state.local_dir.parent().map(Path::to_path_buf) {
                state.navigate_local(parent, exited);
            }
        }
        SftpPane::Remote => {
            let exited = state
                .remote_cwd
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let parent = remote_parent(&state.remote_cwd);
            state.navigate_remote(parent, exited);
        }
    }
}

fn navigate_home_dir(state: &mut SftpModalState, pane: SftpPane) {
    match pane {
        SftpPane::Local => {
            if let Some(home) = dirs::home_dir() {
                state.navigate_local(home, None);
            }
        }
        SftpPane::Remote => {
            let home = state.remote_home.clone();
            state.navigate_remote(home, None);
        }
    }
}

fn navigate_prev_dir(state: &mut SftpModalState, pane: SftpPane) {
    match pane {
        SftpPane::Local => {
            if let Some(prev) = state.local_prev_dir.clone() {
                state.navigate_local(prev, None);
            } else {
                state.status_line = Some("尚无上一个本地目录可切换".to_string());
            }
        }
        SftpPane::Remote => {
            if let Some(prev) = state.remote_prev_dir.clone() {
                state.navigate_remote(prev, None);
            } else {
                state.status_line = Some("尚无上一个远程目录可切换".to_string());
            }
        }
    }
}

fn open_goto_path_prompt(state: &mut SftpModalState, pane: SftpPane) {
    let initial = match pane {
        SftpPane::Local => state.local_dir.display().to_string(),
        SftpPane::Remote => state.remote_cwd.clone(),
    };
    state.prompt = Some(SftpPromptState::new(
        pane,
        SftpPromptMode::GotoPath,
        TextInput::new(initial),
    ));
}

struct SftpLayoutRects {
    popup: Rect,
    search: Rect,
    local_pane: Rect,
    remote_pane: Rect,
    progress: Rect,
    footer: Rect,
}

fn compute_sftp_layout(area: Rect, state: &SftpModalState) -> SftpLayoutRects {
    let popup = centered_rect_bounded(92, 90, 74, 160, 20, 42, area);
    let inner = Block::default()
        .borders(Borders::ALL)
        .padding(Padding::new(2, 2, 1, 1))
        .inner(popup);
    let search_h = if state.searching || !state.filter.is_empty() {
        2
    } else {
        0
    };
    let prog_h = if state.progress.is_some() { 2 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(search_h),
            Constraint::Min(6),
            Constraint::Length(prog_h),
            Constraint::Length(2),
        ])
        .split(inner);
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(chunks[1]);
    SftpLayoutRects {
        popup,
        search: chunks[0],
        local_pane: panes[0],
        remote_pane: panes[1],
        progress: chunks[2],
        footer: chunks[3],
    }
}

fn pane_inner_parts(pane_rect: Rect) -> (Rect, Rect) {
    let inner = Block::default().borders(Borders::ALL).inner(pane_rect);
    let sub = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);
    (sub[0], sub[1])
}

/// Handle mouse click, double-click, toolbar actions, and wheel scrolling inside `AppView::Sftp`.
pub fn handle_sftp_mouse(mouse: MouseEvent, area: Rect, state: &mut SftpModalState) {
    if state.prompt.is_some() {
        return;
    }
    let layout = compute_sftp_layout(area, state);
    let col = mouse.column;
    let row = mouse.row;
    let in_rect = |r: Rect| {
        col >= r.x
            && col < r.x.saturating_add(r.width)
            && row >= r.y
            && row < r.y.saturating_add(r.height)
    };
    let pane_hit = if in_rect(layout.local_pane) {
        Some((SftpPane::Local, layout.local_pane))
    } else if in_rect(layout.remote_pane) {
        Some((SftpPane::Remote, layout.remote_pane))
    } else {
        None
    };

    let Some((pane, pane_rect)) = pane_hit else {
        return;
    };

    match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            state.focus = pane;
            let len = state.visible_entries(pane).len();
            if len > 0 {
                let c = state.cursor_mut(pane);
                if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    *c = c.saturating_sub(1);
                } else {
                    *c = (*c + 1).min(len - 1);
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            state.focus = pane;
            if pane == SftpPane::Remote && state.connecting {
                return;
            }
            let (nav_rect, list_rect) = pane_inner_parts(pane_rect);
            if in_rect(nav_rect) {
                let mut x = nav_rect.x.saturating_add(1);
                for (label, action) in SFTP_NAV_BTNS {
                    let w = UnicodeWidthStr::width(label) as u16;
                    if col >= x && col < x.saturating_add(w) {
                        match action {
                            SftpNavAction::Parent => navigate_parent_dir(state, pane),
                            SftpNavAction::Home => navigate_home_dir(state, pane),
                            SftpNavAction::Back => navigate_prev_dir(state, pane),
                            SftpNavAction::Goto => open_goto_path_prompt(state, pane),
                        }
                        return;
                    }
                    x = x.saturating_add(w).saturating_add(1);
                }
                return;
            }

            if in_rect(list_rect) {
                let visible: Vec<FileItem> =
                    state.visible_entries(pane).into_iter().cloned().collect();
                if visible.is_empty() {
                    return;
                }
                let view_h = list_rect.height.max(1) as usize;
                let cur = match pane {
                    SftpPane::Local => state.local_cursor,
                    SftpPane::Remote => state.remote_cursor,
                };
                let start = if cur >= view_h { cur - view_h + 1 } else { 0 };
                let clicked = start + usize::from(row - list_rect.y);
                if clicked < visible.len() {
                    *state.cursor_mut(pane) = clicked;
                    let now = Instant::now();
                    let is_double = state.last_mouse_click.is_some_and(|(p, idx, at)| {
                        p == pane
                            && idx == clicked
                            && now.duration_since(at) <= Duration::from_millis(400)
                    });
                    if is_double {
                        state.last_mouse_click = None;
                        enter_sftp_item(state, pane, &visible[clicked]);
                    } else {
                        state.last_mouse_click = Some((pane, clicked, now));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Render the embedded Xftp-style dual-pane SFTP modal inside `AppView::Sftp`.
pub fn render_sftp_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &SftpModalState,
    theme: &ThemePalette,
) {
    let layout = compute_sftp_layout(area, state);
    frame.render_widget(Clear, layout.popup);

    let mode_tag = if state.reused_tab {
        "复用会话"
    } else {
        "独立连接"
    };
    let title = format!(
        "SFTP 文件管理 — {} ({}) [{}]",
        state.node_name, state.node_addr, mode_tag
    );
    let block = modal_block(&title, theme);
    frame.render_widget(block, layout.popup);

    if layout.search.height > 0 {
        let mut spans = vec![Span::styled(
            " / 过滤: ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )];
        if state.searching {
            spans.extend(text_with_cursor_spans(
                state.filter.as_str(),
                state.filter.clamped_cursor(),
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                theme.accent,
                theme.bg,
            ));
        } else {
            spans.push(Span::styled(
                state.filter.as_str().to_string(),
                Style::default().fg(theme.white),
            ));
        }
        frame.render_widget(
            Paragraph::new(vec![Line::from(spans), Line::from("")])
                .style(Style::default().bg(theme.surface)),
            layout.search,
        );
    }

    render_sftp_pane(frame, layout.local_pane, state, SftpPane::Local, theme);
    render_sftp_pane(frame, layout.remote_pane, state, SftpPane::Remote, theme);

    if let Some(prog) = &state.progress {
        let ratio = if prog.file_total == 0 {
            1.0
        } else {
            (prog.file_bytes as f64 / prog.file_total as f64).clamp(0.0, 1.0)
        };
        let speed_eta = if let Some(job) = state.active_job() {
            let eta = job
                .eta_secs
                .map(format_eta_secs)
                .unwrap_or_else(|| "--:--".to_string());
            let q = state.queued_count();
            if q > 0 {
                format!(
                    " · {}/s · ETA {eta} · 队列:{q}",
                    format_byte_size(job.speed_bps)
                )
            } else {
                format!(" · {}/s · ETA {eta}", format_byte_size(job.speed_bps))
            }
        } else {
            String::new()
        };
        let label = format!(
            "({}/{}) {} · {}/{}{}",
            (prog.completed_files + 1).min(prog.total_files.max(1)),
            prog.total_files.max(1),
            truncate_display_width(&prog.current_file, 24),
            format_byte_size(prog.file_bytes),
            format_byte_size(prog.file_total),
            speed_eta
        );
        let gauge = Gauge::default()
            .gauge_style(
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.badge_bg)
                    .add_modifier(Modifier::BOLD),
            )
            .ratio(ratio)
            .label(label);
        frame.render_widget(gauge, layout.progress);
    }

    let status_text = state.status_line.as_deref().unwrap_or("");
    let mut hints = keycap_spans("Enter/Bksp", "目录", theme);
    hints.extend(keycap_spans("g/~/-", "跳转/家/返回", theme));
    hints.extend(keycap_spans("Space", "选", theme));
    hints.extend(keycap_spans(
        "u/F5",
        if state.focus == SftpPane::Local {
            "传→"
        } else {
            "←下"
        },
        theme,
    ));
    hints.extend(keycap_spans("R/S/e/X", "续/同/编/停", theme));
    hints.extend(keycap_spans("n/r/d/c", "管", theme));
    hints.extend(keycap_spans("ESC", "退", theme));
    let footer_lines = vec![
        Line::from(Span::styled(
            format!(" {status_text}"),
            Style::default().fg(theme.yellow),
        )),
        Line::from(hints),
    ];
    frame.render_widget(
        Paragraph::new(footer_lines).style(Style::default().bg(theme.surface)),
        layout.footer,
    );

    if let Some(prompt) = &state.prompt {
        render_sftp_prompt_overlay(frame, layout.popup, prompt, theme);
    }
}

fn render_sftp_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &SftpModalState,
    pane: SftpPane,
    theme: &ThemePalette,
) {
    let focused = state.focus == pane;
    let border_color = if focused { theme.accent } else { theme.border };
    let title = match pane {
        SftpPane::Local => format!(" 本地: {} ", state.local_dir.display()),
        SftpPane::Remote => format!(" 远程: {} ", state.remote_cwd),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.surface))
        .title(Span::styled(
            truncate_display_width(&title, area.width.saturating_sub(4) as usize),
            Style::default()
                .fg(if focused { theme.cyan } else { theme.muted })
                .add_modifier(Modifier::BOLD),
        ));
    frame.render_widget(block, area);
    let (nav_rect, list_rect) = pane_inner_parts(area);

    let mut nav_spans = vec![Span::styled(" ", Style::default().bg(theme.surface))];
    for (idx, (label, _)) in SFTP_NAV_BTNS.iter().enumerate() {
        nav_spans.push(Span::styled(
            *label,
            Style::default()
                .fg(if focused { theme.cyan } else { theme.muted })
                .bg(theme.badge_bg),
        ));
        if idx + 1 < SFTP_NAV_BTNS.len() {
            nav_spans.push(Span::styled(" ", Style::default().bg(theme.surface)));
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(nav_spans)).style(Style::default().bg(theme.surface)),
        nav_rect,
    );

    if pane == SftpPane::Remote && state.connecting {
        frame.render_widget(
            Paragraph::new(" ◌ 正在建立 SFTP 会话...")
                .style(Style::default().fg(theme.yellow).bg(theme.surface)),
            list_rect,
        );
        return;
    }

    let visible = state.visible_entries(pane);
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(" (空目录)").style(Style::default().fg(theme.muted).bg(theme.surface)),
            list_rect,
        );
        return;
    }

    let cursor = match pane {
        SftpPane::Local => state.local_cursor,
        SftpPane::Remote => state.remote_cursor,
    };
    let selected_set = match pane {
        SftpPane::Local => &state.local_selected,
        SftpPane::Remote => &state.remote_selected,
    };
    let view_h = list_rect.height.max(1) as usize;
    let start = if cursor >= view_h {
        cursor - view_h + 1
    } else {
        0
    };
    let end = (start + view_h).min(visible.len());
    let name_w = (list_rect.width as usize).saturating_sub(24).max(10);

    let items: Vec<ListItem<'_>> = visible[start..end]
        .iter()
        .enumerate()
        .map(|(rel, item)| {
            let abs = start + rel;
            let is_cur = abs == cursor;
            let is_checked = selected_set.contains(&item.name);
            let bg = if is_cur && focused {
                theme.sel_bg
            } else {
                theme.surface
            };
            let marker = if is_cur && focused {
                "▎"
            } else if is_cur {
                "·"
            } else {
                " "
            };
            let check = if is_checked { "✓ " } else { "  " };
            let (icon, name_color) = if item.is_dir {
                ("📁 ", theme.cyan)
            } else if item.is_symlink {
                ("🔗 ", theme.magenta)
            } else {
                ("📄 ", theme.white)
            };
            let size_str = if item.is_dir {
                "<DIR>".to_string()
            } else {
                format_byte_size(item.size)
            };
            let perm_str = format_permissions(item.permissions, item.is_dir, item.is_symlink);
            let name_disp =
                pad_to_display_width(&truncate_display_width(&item.name, name_w), name_w);
            ListItem::new(Line::from(vec![
                Span::styled(
                    marker,
                    Style::default()
                        .fg(theme.accent)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    check,
                    Style::default()
                        .fg(theme.green)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(icon, Style::default().bg(bg)),
                Span::styled(name_disp, Style::default().fg(name_color).bg(bg)),
                Span::styled(
                    format!(" {:>6} ", size_str),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(perm_str, Style::default().fg(theme.muted).bg(bg)),
            ]))
            .style(Style::default().bg(bg))
        })
        .collect();

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.surface)),
        list_rect,
    );
}

fn render_sftp_prompt_overlay(
    frame: &mut Frame<'_>,
    parent_area: Rect,
    prompt: &SftpPromptState,
    theme: &ThemePalette,
) {
    let box_area = centered_rect_bounded(64, 30, 44, 72, 7, 9, parent_area);
    frame.render_widget(Clear, box_area);
    let side = match prompt.pane {
        SftpPane::Local => "本地",
        SftpPane::Remote => "远程",
    };
    let title = match &prompt.mode {
        SftpPromptMode::Mkdir => format!("新建{side}目录"),
        SftpPromptMode::Rename { old_name } => format!("重命名{side}: {old_name}"),
        SftpPromptMode::Chmod { target } => format!("修改远程权限 (八进制): {target}"),
        SftpPromptMode::GotoPath => format!("跳转到{side}目录"),
        SftpPromptMode::ConfirmDelete { targets } => {
            format!("确认删除 {} 个{side}条目？(按 y/Enter 确认)", targets.len())
        }
    };
    let block = modal_block(&title, theme);
    let inner = block.inner(box_area);
    frame.render_widget(block, box_area);

    let mut lines = Vec::new();
    match &prompt.mode {
        SftpPromptMode::ConfirmDelete { targets } => {
            let preview = targets.join(", ");
            lines.push(Line::from(Span::styled(
                truncate_display_width(&preview, inner.width as usize),
                Style::default().fg(theme.red),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "输入 yes + Enter 或按 y 执行删除，ESC 取消",
                Style::default().fg(theme.muted),
            )));
        }
        _ => {
            let mut spans = vec![Span::styled(" > ", Style::default().fg(theme.accent))];
            spans.extend(text_with_cursor_spans(
                prompt.input.as_str(),
                prompt.input.clamped_cursor(),
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                theme.accent,
                theme.bg,
            ));
            lines.push(Line::from(spans));
            lines.push(Line::from(""));
            let hint = match prompt.mode {
                SftpPromptMode::GotoPath => "Enter 跳转 · Tab 补全 · ↑↓ 历史 · 支持 ~/.. /-",
                _ => "Enter 确认 · ESC 取消",
            };
            lines.push(Line::from(Span::styled(
                hint,
                Style::default().fg(theme.muted),
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.surface)),
        inner,
    );
}
