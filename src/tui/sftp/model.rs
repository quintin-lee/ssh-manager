use crate::ssh::sftp::TransferProgress;
use crate::t;
use crate::tui::input::TextInput;
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

pub const MAX_EDIT_FILE_BYTES: u64 = 5 * 1024 * 1024;
static EDIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
    SyncUp,
    SyncDown,
}

/// 传输任务状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferJobStatus {
    Queued,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

/// 传输任务。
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

/// 挂起的远程文件编辑（下载 -> 本地编辑 -> 上传）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRemoteEdit {
    pub remote_path: String,
    pub local_temp_path: PathBuf,
    pub original_bytes: Vec<u8>,
}

/// 远程编辑临时文件路径。
pub fn remote_edit_temp_path(remote_path: &str) -> PathBuf {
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
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let rand = {
        use std::hash::{BuildHasher, Hasher};
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    std::env::temp_dir().join(format!(
        "sshm-edit-{}-{seq}-{nanos:08x}{rand:08x}-{safe}",
        std::process::id()
    ))
}

/// SFTP left-right dual panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SftpPane {
    Local,
    Remote,
}

/// SFTP 提示模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SftpPromptMode {
    Mkdir,
    Rename { old_name: String },
    Chmod { target: String },
    GotoPath,
    ConfirmDelete { targets: Vec<String> },
}

/// SFTP 提示状态。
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

/// 文件条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub permissions: u32,
}

impl From<crate::ssh::sftp::SftpEntry> for FileItem {
    fn from(value: crate::ssh::sftp::SftpEntry) -> Self {
        Self {
            name: value.name,
            is_dir: value.is_dir,
            is_symlink: value.is_symlink,
            size: value.size,
            permissions: value.permissions,
        }
    }
}

/// SFTP 工作线程命令。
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

/// SFTP 工作线程事件。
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

/// SFTP layout rect (for rendering).
#[derive(Debug, Clone, Copy)]
pub struct SftpLayoutRects {
    pub header: Rect,
    pub local_pane: Rect,
    pub remote_pane: Rect,
    pub local_list: Rect,
    pub remote_list: Rect,
    pub local_status: Rect,
    pub remote_status: Rect,
    pub bottom: Rect,
}

/// 单个 SFTP 面板的过滤与隐藏文件状态。
#[derive(Debug, Default)]
pub struct SftpFilterState {
    pub show_hidden: bool,
    pub filter: TextInput,
    pub searching: bool,
}

/// SFTP 双栏模态状态。
#[derive(Debug)]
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
    pub local_cursor_history: HashMap<PathBuf, usize>,
    pub remote_cwd: String,
    pub remote_home: String,
    pub remote_prev_dir: Option<String>,
    pub remote_dir_history: Vec<String>,
    pub remote_entries: Vec<FileItem>,
    pub remote_cursor: usize,
    pub remote_selected: HashSet<String>,
    pub remote_cursor_history: HashMap<String, usize>,
    pub pending_local_focus: Option<String>,
    pub pending_remote_focus: Option<String>,
    pub last_mouse_click: Option<(SftpPane, usize, Instant)>,
    pub local_filter_state: SftpFilterState,
    pub remote_filter_state: SftpFilterState,
    pub prompt: Option<SftpPromptState>,
    pub progress: Option<TransferProgress>,
    pub jobs: Vec<TransferJob>,
    pub next_job_id: usize,
    pub pending_edit: Option<PendingRemoteEdit>,
    pub status_line: Option<String>,
    pub cancel_flag: Arc<AtomicBool>,
    pub cmd_tx: Option<tokio::sync::mpsc::UnboundedSender<SftpWorkerCmd>>,
    pub event_rx: Option<tokio::sync::mpsc::UnboundedReceiver<SftpWorkerEvent>>,
    pub worker_abort: Option<tokio::task::AbortHandle>,
}

impl SftpModalState {
    /// Build an initial SFTP state with loaded local entries (used by both runtime and unit tests).
    pub fn new_offline(
        node: &crate::config::model::Node,
        local_dir: PathBuf,
        reused_tab: bool,
    ) -> Self {
        let local_entries = crate::tui::sftp::dir::read_local_dir(&local_dir).unwrap_or_default();
        let mut local_hist = Vec::new();
        crate::tui::sftp::dir::record_dir_history(&mut local_hist, local_dir.display().to_string());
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
            local_cursor_history: HashMap::new(),
            remote_cwd: "/".to_string(),
            remote_home: "/".to_string(),
            remote_prev_dir: None,
            remote_dir_history: Vec::new(),
            remote_entries: Vec::new(),
            remote_cursor: 0,
            remote_selected: HashSet::new(),
            remote_cursor_history: HashMap::new(),
            pending_local_focus: None,
            pending_remote_focus: None,
            last_mouse_click: None,
            local_filter_state: SftpFilterState::default(),
            remote_filter_state: SftpFilterState::default(),
            prompt: None,
            progress: None,
            jobs: Vec::new(),
            next_job_id: 1,
            pending_edit: None,
            status_line: Some(t!("tui.sftp_init")),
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
            // Save current cursor for current directory before leaving.
            self.local_cursor_history
                .insert(self.local_dir.clone(), self.local_cursor);
            self.local_prev_dir = Some(self.local_dir.clone());
            self.local_dir = canonical.clone();
            crate::tui::sftp::dir::record_dir_history(
                &mut self.local_dir_history,
                canonical.display().to_string(),
            );
        }
        self.local_selected.clear();
        self.local_cursor = self
            .local_cursor_history
            .get(&canonical)
            .copied()
            .unwrap_or(0);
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
        while self.jobs.len() > 20 {
            let Some(pos) = self.jobs.iter().position(|j| {
                matches!(
                    j.status,
                    TransferJobStatus::Done
                        | TransferJobStatus::Failed(_)
                        | TransferJobStatus::Cancelled
                )
            }) else {
                break;
            };
            self.jobs.remove(pos);
        }
        id
    }

    pub fn reload_local(&mut self) {
        match crate::tui::sftp::dir::read_local_dir(&self.local_dir) {
            Ok(entries) => {
                self.local_entries = entries;
                self.local_selected
                    .retain(|n| self.local_entries.iter().any(|e| &e.name == n));
                let len = crate::tui::sftp::dir::filtered_items(
                    &self.local_entries,
                    self.local_filter_state.show_hidden,
                    self.local_filter_state.filter.as_str(),
                )
                .len();
                if len == 0 {
                    self.local_cursor = 0;
                } else {
                    self.local_cursor = self.local_cursor.min(len - 1);
                }
            }
            Err(err) => {
                self.status_line = Some(t!("tui.sftp_read_local_failed", "err", err.to_string()));
            }
        }
    }

    pub fn filter_state(&self, pane: SftpPane) -> &SftpFilterState {
        match pane {
            SftpPane::Local => &self.local_filter_state,
            SftpPane::Remote => &self.remote_filter_state,
        }
    }

    pub fn filter_state_mut(&mut self, pane: SftpPane) -> &mut SftpFilterState {
        match pane {
            SftpPane::Local => &mut self.local_filter_state,
            SftpPane::Remote => &mut self.remote_filter_state,
        }
    }

    pub fn visible_entries(&self, pane: SftpPane) -> Vec<&FileItem> {
        let state = self.filter_state(pane);
        let entries = match pane {
            SftpPane::Local => &self.local_entries,
            SftpPane::Remote => &self.remote_entries,
        };
        crate::tui::sftp::dir::filtered_items(entries, state.show_hidden, state.filter.as_str())
    }

    pub fn cursor_mut(&mut self, pane: SftpPane) -> &mut usize {
        match pane {
            SftpPane::Local => &mut self.local_cursor,
            SftpPane::Remote => &mut self.remote_cursor,
        }
    }

    pub fn cursor(&self, pane: SftpPane) -> usize {
        match pane {
            SftpPane::Local => self.local_cursor,
            SftpPane::Remote => self.remote_cursor,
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
        // Let the worker observe cancel/Close and finish cleanup instead of
        // aborting it mid-write. The abort handle is simply released.
        self.worker_abort = None;
    }

    /// Drain pending background SFTP worker events and apply them to UI state.
    pub fn poll_events(&mut self, _toast_message: &mut Option<String>) {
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
                    crate::tui::sftp::dir::record_dir_history(
                        &mut self.remote_dir_history,
                        cwd.clone(),
                    );
                    self.remote_entries = entries;
                    self.remote_cursor = 0;
                    self.remote_selected.clear();
                    self.status_line = Some(if reused_tab {
                        t!("ui.sftp.opened_reusing")
                    } else {
                        t!("ui.sftp.session_connected")
                    });
                }
                SftpWorkerEvent::RemoteDir { cwd, entries } => {
                    if cwd != self.remote_cwd {
                        self.remote_cursor_history
                            .insert(self.remote_cwd.clone(), self.remote_cursor);
                        self.remote_prev_dir = Some(self.remote_cwd.clone());
                        self.remote_cwd = cwd.clone();
                        crate::tui::sftp::dir::record_dir_history(
                            &mut self.remote_dir_history,
                            cwd.clone(),
                        );
                    }
                    self.remote_entries = entries;
                    self.remote_selected.clear();
                    self.remote_cursor = self
                        .remote_cursor_history
                        .get(&self.remote_cwd)
                        .copied()
                        .unwrap_or(0);
                    if let Some(child) = self.pending_remote_focus.take() {
                        if let Some(pos) = self
                            .visible_entries(SftpPane::Remote)
                            .iter()
                            .position(|e| e.name == child)
                        {
                            self.remote_cursor = pos;
                        }
                    }
                }
                SftpWorkerEvent::JobStarted { job_id } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.status = TransferJobStatus::Running;
                        job.started_at = Some(Instant::now());
                    }
                    self.status_line = Some(t!("tui.sftp_transferring"));
                }
                SftpWorkerEvent::JobProgress {
                    job_id,
                    progress,
                    bytes_transferred,
                } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.current_file = progress.current_file.clone();
                        job.file_bytes = progress.file_bytes;
                        job.file_total = progress.file_total;
                        job.bytes_transferred = bytes_transferred;
                        if progress.file_total > 0 && progress.file_bytes > 0 {
                            if let Some(started) = job.started_at {
                                let elapsed = started.elapsed().as_secs_f64();
                                let ratio = progress.file_bytes as f64 / progress.file_total as f64;
                                if ratio > 0.0 {
                                    let total_estimated = elapsed / ratio;
                                    let remaining = total_estimated - elapsed;
                                    job.eta_secs = Some(remaining.max(0.0) as u64);
                                    job.speed_bps =
                                        (progress.file_bytes as f64 / elapsed.max(0.001)) as u64;
                                }
                            }
                        }
                    }
                    self.progress = Some(progress);
                }
                SftpWorkerEvent::JobDone { job_id, summary } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.status = TransferJobStatus::Done;
                        job.summary = Some(summary.clone());
                    }
                    self.progress = None;
                    self.status_line = Some(summary);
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
                    self.status_line = Some(if cancelled {
                        t!("sftp.transfer_cancelled")
                    } else {
                        t!("tui.sftp_transfer_failed", "error", error)
                    });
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
                SftpWorkerEvent::Progress(progress) => {
                    self.progress = Some(progress);
                }
                SftpWorkerEvent::TransferDone { summary } => {
                    self.progress = None;
                    self.status_line = Some(summary);
                }
                SftpWorkerEvent::OpDone {
                    message,
                    refresh_remote,
                } => {
                    self.status_line = Some(message);
                    if refresh_remote {
                        self.send_cmd(SftpWorkerCmd::ListRemote(self.remote_cwd.clone()));
                    }
                }
                SftpWorkerEvent::Error(error) => {
                    self.connecting = false;
                    self.status_line = Some(error);
                }
            }
        }
    }
}
