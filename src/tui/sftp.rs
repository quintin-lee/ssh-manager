use crate::config::model::{ConfigFile, Node};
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
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Gauge, List, ListItem, Paragraph};
use ratatui::Frame;
use std::cmp::Ordering as CmpOrdering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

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
    Upload { items: Vec<(PathBuf, String)> },
    Download { items: Vec<(String, PathBuf)> },
    MkdirRemote(String),
    RenameRemote { old: String, new: String },
    DeleteRemote(Vec<String>),
    ChmodRemote { path: String, mode: u32 },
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
    pub local_entries: Vec<FileItem>,
    pub local_cursor: usize,
    pub local_selected: HashSet<String>,
    pub remote_cwd: String,
    pub remote_entries: Vec<FileItem>,
    pub remote_cursor: usize,
    pub remote_selected: HashSet<String>,
    pub show_hidden: bool,
    pub filter: TextInput,
    pub searching: bool,
    pub prompt: Option<SftpPromptState>,
    pub progress: Option<TransferProgress>,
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
        Self {
            node_name: node.name.clone(),
            node_addr: format!("{}:{}", node.host, node.port),
            reused_tab,
            connecting: true,
            focus: SftpPane::Local,
            local_dir,
            local_entries,
            local_cursor: 0,
            local_selected: HashSet::new(),
            remote_cwd: "/".to_string(),
            remote_entries: Vec::new(),
            remote_cursor: 0,
            remote_selected: HashSet::new(),
            show_hidden: false,
            filter: TextInput::default(),
            searching: false,
            prompt: None,
            progress: None,
            status_line: Some("正在初始化 SFTP 会话...".to_string()),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cmd_tx: None,
            event_rx: None,
            worker_abort: None,
        }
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
                    self.remote_cwd = cwd;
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
                    self.remote_cwd = cwd;
                    self.remote_entries = entries;
                    self.remote_selected.clear();
                    let len = self.visible_entries(SftpPane::Remote).len();
                    self.remote_cursor = if len == 0 {
                        0
                    } else {
                        self.remote_cursor.min(len - 1)
                    };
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
            SftpWorkerCmd::Upload { items } => {
                let total_items = items.len();
                let mut total_files = 0usize;
                let mut total_bytes = 0u64;
                let mut failed = None;
                for (lpath, rpath) in items {
                    let ev_tx_c = ev_tx.clone();
                    let mut on_prog = |p: TransferProgress| {
                        let _ = ev_tx_c.send(SftpWorkerEvent::Progress(p));
                    };
                    match client
                        .upload_path(&lpath, &rpath, true, &cancel_flag, &mut on_prog)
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
                if let Some(err) = failed {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err));
                } else {
                    let _ = ev_tx.send(SftpWorkerEvent::TransferDone {
                        summary: format!(
                            "上传完成: {total_items} 项 ({total_files} 文件, {})",
                            format_byte_size(total_bytes)
                        ),
                    });
                }
            }
            SftpWorkerCmd::Download { items } => {
                let total_items = items.len();
                let mut total_files = 0usize;
                let mut total_bytes = 0u64;
                let mut failed = None;
                for (rpath, lpath) in items {
                    let ev_tx_c = ev_tx.clone();
                    let mut on_prog = |p: TransferProgress| {
                        let _ = ev_tx_c.send(SftpWorkerEvent::Progress(p));
                    };
                    match client
                        .download_path(&rpath, &lpath, true, &cancel_flag, &mut on_prog)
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
                if let Some(err) = failed {
                    let _ = ev_tx.send(SftpWorkerEvent::Error(err));
                } else {
                    let _ = ev_tx.send(SftpWorkerEvent::TransferDone {
                        summary: format!(
                            "下载完成: {total_items} 项 ({total_files} 文件, {})",
                            format_byte_size(total_bytes)
                        ),
                    });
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
    if ctrl && matches!(key.code, KeyCode::Char('c' | 'C')) {
        if state.progress.is_some() {
            state.cancel_flag.store(true, Ordering::Relaxed);
            state.status_line = Some("正在取消当前传输...".to_string());
        } else {
            state.shutdown();
            *view = AppView::List;
        }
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
                } else {
                    prompt.input.handle_edit_key(key);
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
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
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
        KeyCode::Enter => {
            if let Some(item) = current_item {
                if item.is_dir {
                    match focus {
                        SftpPane::Local => {
                            let next = state.local_dir.join(&item.name);
                            state.local_dir = next;
                            state.local_selected.clear();
                            state.local_cursor = 0;
                            state.reload_local();
                        }
                        SftpPane::Remote => {
                            let next = remote_join(&state.remote_cwd, &item.name);
                            state.send_cmd(SftpWorkerCmd::ListRemote(next));
                        }
                    }
                }
            }
        }
        KeyCode::Backspace => match focus {
            SftpPane::Local => {
                if let Some(parent) = state.local_dir.parent().map(Path::to_path_buf) {
                    state.local_dir = parent;
                    state.local_selected.clear();
                    state.local_cursor = 0;
                    state.reload_local();
                }
            }
            SftpPane::Remote => {
                let parent = remote_parent(&state.remote_cwd);
                state.send_cmd(SftpWorkerCmd::ListRemote(parent));
            }
        },
        KeyCode::Char('R') => {
            state.reload_local();
            let cwd = state.remote_cwd.clone();
            state.send_cmd(SftpWorkerCmd::ListRemote(cwd));
            state.status_line = Some("正在刷新双栏目录...".to_string());
        }
        KeyCode::Char('u' | 'U') | KeyCode::F(5) => {
            trigger_pane_transfer(state, status_message);
        }
        KeyCode::Char('n' | 'N') => {
            state.prompt = Some(SftpPromptState {
                pane: focus,
                mode: SftpPromptMode::Mkdir,
                input: TextInput::default(),
            });
        }
        KeyCode::Char('r') => {
            if let Some(item) = current_item {
                state.prompt = Some(SftpPromptState {
                    pane: focus,
                    mode: SftpPromptMode::Rename {
                        old_name: item.name.clone(),
                    },
                    input: TextInput::new(&item.name),
                });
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
                    state.prompt = Some(SftpPromptState {
                        pane: SftpPane::Remote,
                        mode: SftpPromptMode::Chmod { target: item.name },
                        input: TextInput::new(initial),
                    });
                }
            } else {
                state.status_line = Some("权限修改 (c) 仅作用于右侧远程目录".to_string());
            }
        }
        KeyCode::Char('g' | 'G') => {
            let initial = match focus {
                SftpPane::Local => state.local_dir.display().to_string(),
                SftpPane::Remote => state.remote_cwd.clone(),
            };
            state.prompt = Some(SftpPromptState {
                pane: focus,
                mode: SftpPromptMode::GotoPath,
                input: TextInput::new(initial),
            });
        }
        KeyCode::Char('d' | 'D') => {
            let targets = collect_target_names(state, focus);
            if !targets.is_empty() {
                state.prompt = Some(SftpPromptState {
                    pane: focus,
                    mode: SftpPromptMode::ConfirmDelete { targets },
                    input: TextInput::default(),
                });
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

fn trigger_pane_transfer(state: &mut SftpModalState, status_message: &mut Option<String>) {
    if state.connecting {
        state.status_line = Some("SFTP 仍在连接中，请稍候...".to_string());
        return;
    }
    if state.progress.is_some() {
        state.status_line = Some("已有传输任务进行中 (Ctrl+C 可取消)".to_string());
        return;
    }
    let targets = collect_target_names(state, state.focus);
    if targets.is_empty() {
        state.status_line = Some("当前目录无可选传输条目".to_string());
        return;
    }
    state.cancel_flag.store(false, Ordering::Relaxed);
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
            state.send_cmd(SftpWorkerCmd::Upload { items: pairs });
            let msg = format!("开始上传 {count} 个条目...");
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
            state.send_cmd(SftpWorkerCmd::Download { items: pairs });
            let msg = format!("开始下载 {count} 个条目...");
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
                    let target = PathBuf::from(&val);
                    if target.is_dir() {
                        state.local_dir = target;
                        state.local_selected.clear();
                        state.local_cursor = 0;
                        state.reload_local();
                    } else {
                        state.status_line = Some(format!("本地目录不存在: {val}"));
                    }
                }
                SftpPane::Remote => {
                    state.send_cmd(SftpWorkerCmd::ListRemote(val));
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

/// Render the embedded Xftp-style dual-pane SFTP modal inside `AppView::Sftp`.
pub fn render_sftp_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &SftpModalState,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(92, 90, 74, 160, 20, 42, area);
    frame.render_widget(Clear, popup);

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
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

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

    if search_h > 0 {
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
            chunks[0],
        );
    }

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(chunks[1]);

    render_sftp_pane(frame, panes[0], state, SftpPane::Local, theme);
    render_sftp_pane(frame, panes[1], state, SftpPane::Remote, theme);

    if let Some(prog) = &state.progress {
        let ratio = if prog.file_total == 0 {
            1.0
        } else {
            (prog.file_bytes as f64 / prog.file_total as f64).clamp(0.0, 1.0)
        };
        let label = format!(
            "({}/{}) {} · {}/{}",
            (prog.completed_files + 1).min(prog.total_files.max(1)),
            prog.total_files.max(1),
            truncate_display_width(&prog.current_file, 28),
            format_byte_size(prog.file_bytes),
            format_byte_size(prog.file_total)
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
        frame.render_widget(gauge, chunks[2]);
    }

    let status_text = state.status_line.as_deref().unwrap_or("");
    let mut hints = keycap_spans("Tab/←→", "切栏", theme);
    hints.extend(keycap_spans("Space", "多选", theme));
    hints.extend(keycap_spans(
        "u/F5",
        if state.focus == SftpPane::Local {
            "上传→"
        } else {
            "←下载"
        },
        theme,
    ));
    hints.extend(keycap_spans("n/r/d/c", "目录/改名/删/权限", theme));
    hints.extend(keycap_spans("/ g .", "过滤/跳转/隐藏", theme));
    hints.extend(keycap_spans("ESC", "退出", theme));
    let footer_lines = vec![
        Line::from(Span::styled(
            format!(" {status_text}"),
            Style::default().fg(theme.yellow),
        )),
        Line::from(hints),
    ];
    frame.render_widget(
        Paragraph::new(footer_lines).style(Style::default().bg(theme.surface)),
        chunks[3],
    );

    if let Some(prompt) = &state.prompt {
        render_sftp_prompt_overlay(frame, popup, prompt, theme);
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
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if pane == SftpPane::Remote && state.connecting {
        frame.render_widget(
            Paragraph::new(" ◌ 正在建立 SFTP 会话...")
                .style(Style::default().fg(theme.yellow).bg(theme.surface)),
            inner,
        );
        return;
    }

    let visible = state.visible_entries(pane);
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(" (空目录)").style(Style::default().fg(theme.muted).bg(theme.surface)),
            inner,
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
    let view_h = inner.height.max(1) as usize;
    let start = if cursor >= view_h {
        cursor - view_h + 1
    } else {
        0
    };
    let end = (start + view_h).min(visible.len());
    let name_w = (inner.width as usize).saturating_sub(24).max(10);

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
        inner,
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
            lines.push(Line::from(Span::styled(
                "Enter 确认 · ESC 取消",
                Style::default().fg(theme.muted),
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.surface)),
        inner,
    );
}
