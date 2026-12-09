pub mod filter;
pub mod form;
pub mod input;
pub mod render;
pub mod session;
pub mod sftp;
pub mod terminal;
pub mod theme;
pub mod tree;

use crate::config::model::{
    parse_config_str, validate_config, validate_config_str, ConfigFile, Node,
};
use crate::config::secret::expand_tilde;
use crate::config::writer::{
    append_node_preserving_comments, delete_node_preserving_comments,
    replace_node_preserving_comments,
};
use crate::config::{backup_config, enforce_permissions_600, ResolvedConfig};
use crate::error::AppError;
use crate::history::{
    default_history_path, load_recent_connections, record_connection, HistoryEntry,
};
use crate::import_export::{
    decode_config_base64, encode_config_base64, export_ssh_config_str, import_ssh_config_from_path,
    redact_config_passwords_str,
};
use crate::probe::{resolve_probe_target, ProbeManager, ProbeStatus};
use crate::ssh::jump::ConnectedChain;
use crate::ssh::{default_known_hosts_path, parse_tunnel_rule, InteractionPrompt};
use crate::tui::filter::{build_visible_nodes_in_group, cycle_group_filter, SortMode};
use crate::tui::form::{FormField, NodeFormState};
use crate::tui::input::{edit_string_with_cursor, insert_str_at_cursor, TextInput};
use crate::tui::render::{
    compute_sidebar_width, compute_terminal_pane_sizes, compute_workspace_layout, render_app,
    AppView, AuthPromptKind, AuthPromptModalState, CommandPaletteState, CommandSnippet,
    IoInputMode, IoPromptState, PaletteAction, RenderContext, SnippetAddDraft, SnippetsState,
    ToastLevel, TunnelModalState, TunnelRow, WorkspaceLayout, SIDEBAR_WIDTH_DEFAULT_PCT,
    SIDEBAR_WIDTH_MAX_PCT, SIDEBAR_WIDTH_MIN_PCT,
};
use crate::tui::session::{
    spawn_tab_channel_task, ActiveTunnelInfo, SessionCmd, SessionManager, SftpReqTx, SplitMode,
    SplitPane, TabStatus, TunnelReq, TunnelReqTx, WorkspaceFocus,
};
use crate::tui::sftp::{
    handle_sftp_key, handle_sftp_mouse, spawn_sftp_worker_connect, spawn_sftp_worker_from_tab,
    PendingRemoteEdit, SftpModalState, SftpWorkerCmd,
};
use crate::tui::terminal::{
    encode_key_event, encode_osc52_copy, format_terminal_paste, TermPos, TermScreen,
};
use crate::tui::theme::{load_theme, save_theme, ThemePalette, THEME_NAMES};
use crate::tui::tree::{
    build_tree_rows, find_group_header_row, find_row_for_node, nth_shortcut_node,
    visible_node_at_row, TreeRow,
};
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 正在连接的节点信息，用于在全屏模式 / 原生 PTY 下显示"连接中..."状态。
#[derive(Debug, Clone)]
pub struct ConnectingInfo {
    pub node: crate::config::model::Node,
    pub started_at: std::time::Instant,
    pub native_pty: bool,
    pub abort_handle: Option<tokio::task::AbortHandle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPromptReply {
    Text(String),
    Bool(bool),
}

pub struct AuthPromptRequest {
    pub kind: AuthPromptKind,
    pub reply: std::sync::mpsc::SyncSender<Result<AuthPromptReply, AppError>>,
}

pub struct ActiveAuthPrompt {
    pub modal: AuthPromptModalState,
    pub reply: std::sync::mpsc::SyncSender<Result<AuthPromptReply, AppError>>,
}

/// Interactive `InteractionPrompt` bridging background SSH tasks to TUI modal dialogs.
pub struct TuiPrompter {
    pub tx: std::sync::mpsc::Sender<AuthPromptRequest>,
}

impl TuiPrompter {
    fn request(&self, kind: AuthPromptKind) -> Result<AuthPromptReply, AppError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(AuthPromptRequest {
                kind,
                reply: reply_tx,
            })
            .map_err(|_| AppError::Message("TUI 认证窗口已关闭".to_string()))?;

        let recv_res = if tokio::runtime::Handle::try_current().is_ok_and(|h| {
            matches!(
                h.runtime_flavor(),
                tokio::runtime::RuntimeFlavor::MultiThread
            )
        }) {
            tokio::task::block_in_place(|| reply_rx.recv())
        } else {
            reply_rx.recv()
        };

        recv_res.map_err(|_| AppError::Message("认证输入已取消".to_string()))?
    }
}

impl InteractionPrompt for TuiPrompter {
    fn prompt_secret(&self, prompt: &str) -> Result<String, AppError> {
        match self.request(AuthPromptKind::Secret {
            prompt: prompt.to_string(),
        })? {
            AuthPromptReply::Text(s) => Ok(s),
            AuthPromptReply::Bool(_) => Err(AppError::Message("无效的凭据响应".to_string())),
        }
    }

    fn prompt_text(&self, prompt: &str) -> Result<String, AppError> {
        match self.request(AuthPromptKind::Text {
            prompt: prompt.to_string(),
        })? {
            AuthPromptReply::Text(s) => Ok(s),
            AuthPromptReply::Bool(_) => Err(AppError::Message("无效的交互响应".to_string())),
        }
    }

    fn confirm_host_key(
        &self,
        host: &str,
        port: u16,
        key_type: &str,
        fingerprint: &str,
    ) -> Result<bool, AppError> {
        match self.request(AuthPromptKind::ConfirmHostKey {
            host: host.to_string(),
            port,
            key_type: key_type.to_string(),
            fingerprint: fingerprint.to_string(),
        })? {
            AuthPromptReply::Bool(accept) => Ok(accept),
            AuthPromptReply::Text(_) => Ok(false),
        }
    }
}

struct ConnectResultMsg {
    tab_id: Option<usize>,
    node: Node,
    native_pty: bool,
    result: Result<ConnectedChain, AppError>,
}

struct ConnectCtx<'a> {
    rt: &'a tokio::runtime::Runtime,
    conn_tx: &'a std::sync::mpsc::Sender<ConnectResultMsg>,
    auth_tx: &'a std::sync::mpsc::Sender<AuthPromptRequest>,
    cfg: &'a ConfigFile,
    known_hosts_path: &'a std::path::Path,
    home: &'a std::path::Path,
}

#[derive(Debug, Default)]
pub struct TuiMutationState {
    deleted_backup_yaml: Option<String>,
}

impl TuiMutationState {
    pub fn record_delete_snapshot(&mut self, yaml: String) {
        self.deleted_backup_yaml = Some(yaml);
    }

    pub fn take_undo(&mut self) -> Option<String> {
        self.deleted_backup_yaml.take()
    }

    pub fn invalidate_undo(&mut self) {
        self.deleted_backup_yaml = None;
    }

    pub fn has_undo(&self) -> bool {
        self.deleted_backup_yaml.is_some()
    }
}

pub fn sanitize_base64_paste(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_whitespace()).collect()
}

#[derive(Debug, Clone)]
pub struct StatusToast {
    pub level: ToastLevel,
    pub text: String,
    pub expires_at: std::time::Instant,
}

impl StatusToast {
    pub fn new(level: ToastLevel, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
            expires_at: std::time::Instant::now() + Duration::from_secs(4),
        }
    }

    pub fn infer(text: impl Into<String>) -> Self {
        let s: String = text.into();
        let level =
            if s.contains("失败") || s.contains("错误") || s.contains("拒绝") || s.contains("异常")
            {
                ToastLevel::Error
            } else if s.contains("无法")
                || s.contains("请先")
                || s.contains("不可")
                || s.contains("警告")
                || s.contains("取消")
            {
                ToastLevel::Warn
            } else if s.contains("成功")
                || s.contains("已复制")
                || s.contains("已保存")
                || s.contains("已导出")
                || s.contains("已打开")
                || s.contains("已广播")
                || s.contains("已删除")
                || s.contains("已撤销")
            {
                ToastLevel::Success
            } else {
                ToastLevel::Info
            };
        Self::new(level, s)
    }
}

#[derive(Debug, Clone, Default)]
pub struct MouseInteractionState {
    pub last_sidebar_click: Option<(usize, std::time::Instant)>,
    pub drag_pane: Option<SplitPane>,
    pub drag_anchor: Option<TermPos>,
    pub resizing_sidebar: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MouseAction {
    None,
    ConnectSelected,
    Copied(String),
}

#[derive(Debug, Clone)]
pub struct ListUiState {
    pub filter: TextInput,
    pub group_filter: Option<String>,
    pub collapsed_groups: HashSet<String>,
    pub sidebar_visible: bool,
    pub sidebar_width_pct: u16,
    pub mouse_enabled: bool,
    pub searching: bool,
    pub selected_idx: usize,
    pub scroll_offset: usize,
    pub pending_select_id: Option<usize>,
    pub pending_select_group: Option<String>,
    pub delete_mode: bool,
    pub sort_mode: SortMode,
    /// 正在连接的节点，Some 时在全屏模式下显示"连接中..."覆盖层
    pub connecting: Option<ConnectingInfo>,
}

impl PartialEq for ListUiState {
    fn eq(&self, other: &Self) -> bool {
        self.filter == other.filter
            && self.group_filter == other.group_filter
            && self.collapsed_groups == other.collapsed_groups
            && self.sidebar_visible == other.sidebar_visible
            && self.sidebar_width_pct == other.sidebar_width_pct
            && self.mouse_enabled == other.mouse_enabled
            && self.searching == other.searching
            && self.selected_idx == other.selected_idx
            && self.scroll_offset == other.scroll_offset
            && self.pending_select_id == other.pending_select_id
            && self.pending_select_group == other.pending_select_group
            && self.delete_mode == other.delete_mode
            && self.sort_mode == other.sort_mode
            && self.connecting.as_ref().map(|c| &c.node)
                == other.connecting.as_ref().map(|c| &c.node)
    }
}
impl Eq for ListUiState {}

impl Default for ListUiState {
    fn default() -> Self {
        Self {
            filter: TextInput::default(),
            group_filter: None,
            collapsed_groups: HashSet::new(),
            sidebar_visible: true,
            sidebar_width_pct: SIDEBAR_WIDTH_DEFAULT_PCT,
            mouse_enabled: true,
            searching: false,
            selected_idx: 0,
            scroll_offset: 0,
            pending_select_id: None,
            pending_select_group: None,
            delete_mode: false,
            sort_mode: SortMode::Group,
            connecting: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListCommand {
    None,
    Quit,
    RefreshProbes,
    CycleGroup(bool),
    ConnectSelected,
    ConnectNewTabSelected,
    ConnectNativeSelected,
    ConnectIndex(usize),
    DeleteSelected,
    UndoDelete,
    OpenAdd,
    OpenEdit,
    OpenClone,
    OpenPreview,
    OpenHistory,
    OpenThemePicker,
    OpenHelp,
    OpenExport,
    OpenImport,
}

pub fn handle_list_key_event(
    state: &mut ListUiState,
    key: KeyEvent,
    tree_rows: &[TreeRow],
) -> (ListCommand, Option<String>) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let row_count = tree_rows.len();

    if ctrl && key.code == KeyCode::Char('c') {
        state.searching = false;
        state.filter.clear();
        state.group_filter = None;
        state.selected_idx = 0;
        state.scroll_offset = 0;
        state.delete_mode = false;
        return (ListCommand::None, None);
    }

    if (ctrl && matches!(key.code, KeyCode::Char('r' | 'R'))) || key.code == KeyCode::F(5) {
        return (
            ListCommand::RefreshProbes,
            Some("正在刷新节点探活状态...".to_string()),
        );
    }

    if state.searching {
        match key.code {
            KeyCode::Esc => {
                state.searching = false;
                state.filter.clear();
                state.selected_idx = 0;
                state.scroll_offset = 0;
            }
            KeyCode::Enter => {
                state.searching = false;
            }
            KeyCode::Up => {
                state.selected_idx = state.selected_idx.saturating_sub(1);
            }
            KeyCode::Down => {
                if row_count > 0 && state.selected_idx + 1 < row_count {
                    state.selected_idx += 1;
                }
            }
            KeyCode::PageUp => {
                state.selected_idx = state.selected_idx.saturating_sub(10);
            }
            KeyCode::PageDown => {
                if row_count > 0 {
                    state.selected_idx = (state.selected_idx + 10).min(row_count - 1);
                }
            }
            _ => {
                if state.filter.handle_edit_key(key) {
                    state.selected_idx = 0;
                    state.scroll_offset = 0;
                }
            }
        }
        return (ListCommand::None, None);
    }

    if ctrl && matches!(key.code, KeyCode::Char('f' | 'F')) {
        state.delete_mode = false;
        state.searching = true;
        return (ListCommand::None, None);
    }

    if (ctrl && matches!(key.code, KeyCode::Char('b' | 'B'))) || key.code == KeyCode::Char('\\') {
        state.sidebar_visible = !state.sidebar_visible;
        let msg = if state.sidebar_visible {
            "已显示左侧会话树"
        } else {
            "已隐藏左侧会话树 (按 \\ 或 Ctrl+B 恢复)"
        };
        return (ListCommand::None, Some(msg.to_string()));
    }

    match key.code {
        KeyCode::Char('/') => {
            state.delete_mode = false;
            state.searching = true;
            (ListCommand::None, None)
        }
        KeyCode::Tab | KeyCode::Char(']') => {
            state.delete_mode = false;
            (ListCommand::CycleGroup(true), None)
        }
        KeyCode::BackTab | KeyCode::Char('[') => {
            state.delete_mode = false;
            (ListCommand::CycleGroup(false), None)
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.selected_idx = state.selected_idx.saturating_sub(1);
            (ListCommand::None, None)
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if row_count > 0 && state.selected_idx + 1 < row_count {
                state.selected_idx += 1;
            }
            (ListCommand::None, None)
        }
        KeyCode::Left => {
            match tree_rows.get(state.selected_idx) {
                Some(TreeRow::GroupHeader {
                    group, collapsed, ..
                }) => {
                    if !collapsed {
                        state.collapsed_groups.insert(group.clone());
                    }
                }
                Some(TreeRow::Node {
                    visible,
                    in_tree_group: true,
                    ..
                }) => {
                    state.collapsed_groups.insert(visible.node.group.clone());
                    state.pending_select_group = Some(visible.node.group.clone());
                }
                _ => {}
            }
            (ListCommand::None, None)
        }
        KeyCode::Right => {
            if let Some(TreeRow::GroupHeader {
                group, collapsed, ..
            }) = tree_rows.get(state.selected_idx)
            {
                if *collapsed {
                    state.collapsed_groups.remove(group);
                } else if state.selected_idx + 1 < row_count {
                    state.selected_idx += 1;
                }
            }
            (ListCommand::None, None)
        }
        KeyCode::Char(' ') => {
            match tree_rows.get(state.selected_idx) {
                Some(TreeRow::GroupHeader {
                    group, collapsed, ..
                }) => {
                    if *collapsed {
                        state.collapsed_groups.remove(group);
                    } else {
                        state.collapsed_groups.insert(group.clone());
                    }
                }
                Some(TreeRow::Node {
                    visible,
                    in_tree_group: true,
                    ..
                }) => {
                    state.collapsed_groups.insert(visible.node.group.clone());
                    state.pending_select_group = Some(visible.node.group.clone());
                }
                _ => {}
            }
            (ListCommand::None, None)
        }
        KeyCode::PageUp => {
            state.selected_idx = state.selected_idx.saturating_sub(10);
            (ListCommand::None, None)
        }
        KeyCode::PageDown => {
            if row_count > 0 {
                state.selected_idx = (state.selected_idx + 10).min(row_count - 1);
            }
            (ListCommand::None, None)
        }
        KeyCode::Home | KeyCode::Char('g') => {
            state.selected_idx = 0;
            state.scroll_offset = 0;
            (ListCommand::None, None)
        }
        KeyCode::End | KeyCode::Char('G') => {
            if row_count > 0 {
                state.selected_idx = row_count - 1;
            }
            (ListCommand::None, None)
        }
        KeyCode::Esc => {
            if state.delete_mode {
                state.delete_mode = false;
                (ListCommand::None, Some("已取消删除模式".to_string()))
            } else if !state.filter.is_empty() || state.group_filter.is_some() {
                state.filter.clear();
                state.group_filter = None;
                state.selected_idx = 0;
                state.scroll_offset = 0;
                (ListCommand::None, Some("已清除过滤条件".to_string()))
            } else {
                (ListCommand::None, None)
            }
        }
        KeyCode::Enter => {
            if let Some(TreeRow::GroupHeader {
                group, collapsed, ..
            }) = tree_rows.get(state.selected_idx)
            {
                state.delete_mode = false;
                if *collapsed {
                    state.collapsed_groups.remove(group);
                } else {
                    state.collapsed_groups.insert(group.clone());
                }
                (ListCommand::None, None)
            } else if state.delete_mode {
                (ListCommand::DeleteSelected, None)
            } else if key.modifiers.contains(KeyModifiers::SHIFT) {
                (ListCommand::ConnectNewTabSelected, None)
            } else {
                (ListCommand::ConnectSelected, None)
            }
        }
        KeyCode::Char(c @ '1'..='9') if !state.delete_mode => (
            ListCommand::ConnectIndex((c as usize) - ('1' as usize)),
            None,
        ),
        KeyCode::Char('o' | 'O') | KeyCode::F(4) => {
            state.delete_mode = false;
            (ListCommand::ConnectNativeSelected, None)
        }
        KeyCode::Char('s' | 'S') => {
            state.pending_select_id =
                visible_node_at_row(tree_rows, state.selected_idx).map(|v| v.original_id);
            state.sort_mode = state.sort_mode.next();
            (
                ListCommand::None,
                Some(format!("排序方式: 按{}", state.sort_mode.label())),
            )
        }
        KeyCode::Char('d' | 'D') => {
            if matches!(
                tree_rows.get(state.selected_idx),
                Some(TreeRow::GroupHeader { .. })
            ) {
                (
                    ListCommand::None,
                    Some("请先展开并选中具体节点再删除".to_string()),
                )
            } else {
                state.delete_mode = !state.delete_mode;
                (ListCommand::None, None)
            }
        }
        KeyCode::Char('u' | 'U') => (ListCommand::UndoDelete, None),
        KeyCode::Char('a' | 'A') => {
            state.delete_mode = false;
            (ListCommand::OpenAdd, None)
        }
        KeyCode::Char('e' | 'E') => {
            state.delete_mode = false;
            (ListCommand::OpenEdit, None)
        }
        KeyCode::Char('c' | 'C') => {
            state.delete_mode = false;
            (ListCommand::OpenClone, None)
        }
        KeyCode::Char('p' | 'P') => (ListCommand::OpenPreview, None),
        KeyCode::Char('r' | 'R') => (ListCommand::OpenHistory, None),
        KeyCode::Char('t' | 'T') => (ListCommand::OpenThemePicker, None),
        KeyCode::Char('h' | 'H') => (ListCommand::OpenHelp, None),
        KeyCode::Char('x' | 'X') => {
            state.delete_mode = false;
            (ListCommand::OpenExport, None)
        }
        KeyCode::Char('i' | 'I') => {
            state.delete_mode = false;
            (ListCommand::OpenImport, None)
        }
        KeyCode::Char('<' | '-') => {
            state.sidebar_width_pct = state
                .sidebar_width_pct
                .saturating_sub(3)
                .clamp(SIDEBAR_WIDTH_MIN_PCT, SIDEBAR_WIDTH_MAX_PCT);
            (
                ListCommand::None,
                Some(format!("左侧会话树宽度: {}%", state.sidebar_width_pct)),
            )
        }
        KeyCode::Char('>' | '+' | '=') => {
            state.sidebar_width_pct =
                (state.sidebar_width_pct + 3).clamp(SIDEBAR_WIDTH_MIN_PCT, SIDEBAR_WIDTH_MAX_PCT);
            (
                ListCommand::None,
                Some(format!("左侧会话树宽度: {}%", state.sidebar_width_pct)),
            )
        }
        KeyCode::Char('0') => {
            state.sidebar_width_pct = SIDEBAR_WIDTH_DEFAULT_PCT;
            (
                ListCommand::None,
                Some(format!(
                    "已重置左侧会话树宽度: {SIDEBAR_WIDTH_DEFAULT_PCT}%"
                )),
            )
        }
        KeyCode::Char('q' | 'Q') => (ListCommand::Quit, None),
        _ => (ListCommand::None, None),
    }
}

pub fn resolve_history_node<'a>(cfg: &'a ConfigFile, entry: &HistoryEntry) -> Option<&'a Node> {
    cfg.nodes
        .iter()
        .find(|n| n.name == entry.name && n.host == entry.host)
        .or_else(|| cfg.nodes.iter().find(|n| n.name == entry.name))
}

fn current_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn write_suspend_sequence(w: &mut impl io::Write) -> io::Result<()> {
    execute!(
        w,
        DisableBracketedPaste,
        DisableMouseCapture,
        Show,
        LeaveAlternateScreen
    )?;
    w.flush()
}

struct TuiScreenGuard {
    active: bool,
    mouse_enabled: bool,
}

impl TuiScreenGuard {
    fn enter() -> Result<Self, AppError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(
            stdout,
            EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture
        ) {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        Ok(Self {
            active: true,
            mouse_enabled: true,
        })
    }

    fn suspend(&mut self) {
        if self.active {
            let mut stdout = io::stdout();
            let _ = write_suspend_sequence(&mut stdout);
            let _ = disable_raw_mode();
            self.active = false;
        }
    }

    fn resume(&mut self) -> Result<(), AppError> {
        if !self.active {
            enable_raw_mode()?;
            let mut stdout = io::stdout();
            let res = if self.mouse_enabled {
                execute!(
                    stdout,
                    EnterAlternateScreen,
                    EnableBracketedPaste,
                    EnableMouseCapture
                )
            } else {
                execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)
            };
            if let Err(e) = res {
                let _ = disable_raw_mode();
                return Err(e.into());
            }
            self.active = true;
        }
        Ok(())
    }

    fn sync_mouse_capture(&mut self, enabled: bool) {
        if self.mouse_enabled == enabled {
            return;
        }
        self.mouse_enabled = enabled;
        if self.active {
            let mut stdout = io::stdout();
            if enabled {
                let _ = execute!(stdout, EnableMouseCapture);
            } else {
                let _ = execute!(stdout, DisableMouseCapture);
            }
        }
    }
}

impl Drop for TuiScreenGuard {
    fn drop(&mut self) {
        self.suspend();
    }
}

pub fn run_tui(resolved: ResolvedConfig) -> Result<i32, AppError> {
    let rt = tokio::runtime::Runtime::new()?;
    let terminate_requested = Arc::new(AtomicBool::new(false));
    {
        let term_flag = Arc::clone(&terminate_requested);
        rt.spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let mut sighup =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
            tokio::select! {
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = async {
                    if let Some(ref mut s) = sighup {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
            term_flag.store(true, Ordering::Relaxed);
        });
    }

    let mut probe_mgr = ProbeManager::new(rt.handle().clone());
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let history_path = default_history_path(&home);
    let known_hosts_path = default_known_hosts_path(&home);

    // 用于接收后台 SSH 连接任务及认证提示的结果
    let (conn_tx, conn_rx) = std::sync::mpsc::channel::<ConnectResultMsg>();
    let (auth_tx, auth_rx) = std::sync::mpsc::channel::<AuthPromptRequest>();

    let mut raw_yaml = fs::read_to_string(&resolved.path)?;
    let mut cfg: ConfigFile = parse_config_str(&raw_yaml)?;
    let mut theme = load_theme(&resolved.path);
    let mut theme_cursor = theme.index();

    let mut screen = TuiScreenGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;

    let mut view = AppView::List;
    let mut list_state = ListUiState {
        sidebar_width_pct: load_sidebar_width_pct(&resolved.path),
        ..ListUiState::default()
    };
    let mut last_saved_sidebar_pct = list_state.sidebar_width_pct;
    let mut session_mgr = SessionManager::new();
    let mut mutation_state = TuiMutationState::default();
    let mut form: Option<NodeFormState> = None;
    let mut io_prompt: Option<IoPromptState> = None;
    let mut snippets: Option<SnippetsState> = None;
    let mut palette: Option<CommandPaletteState> = None;
    let mut sftp_state: Option<SftpModalState> = None;
    let mut tunnel_state: Option<TunnelModalState> = None;
    let mut active_auth: Option<ActiveAuthPrompt> = None;
    let mut history = load_recent_connections(&history_path, 10);
    let mut history_cursor: usize = 0;
    let mut status_message: Option<String> = None;
    let mut status_toast: Option<StatusToast> = (!resolved.notes.is_empty())
        .then(|| StatusToast::new(ToastLevel::Info, resolved.notes.join(" | ")));
    let mut mouse_state = MouseInteractionState::default();

    loop {
        if terminate_requested.load(Ordering::Relaxed) {
            return Ok(0);
        }
        session_mgr.poll_events();
        for (tab_id, node) in session_mgr.due_reconnect_tabs(std::time::Instant::now()) {
            let cctx = ConnectCtx {
                rt: &rt,
                conn_tx: &conn_tx,
                auth_tx: &auth_tx,
                cfg: &cfg,
                known_hosts_path: &known_hosts_path,
                home: &home,
            };
            reconnect_tab_by_id(&cctx, tab_id, &node, &mut session_mgr, &mut status_message);
        }
        screen.sync_mouse_capture(list_state.mouse_enabled);
        if list_state.sidebar_width_pct != last_saved_sidebar_pct {
            last_saved_sidebar_pct = list_state.sidebar_width_pct;
            if !resolved.read_only {
                let _ = save_sidebar_width_pct(&resolved.path, last_saved_sidebar_pct);
            }
        }
        if let Some(sftp) = sftp_state.as_mut() {
            sftp.poll_events(&mut status_message);
            if let Some(pending_edit) = sftp.take_pending_edit() {
                run_remote_editor_for_sftp(
                    &mut screen,
                    &mut terminal,
                    pending_edit,
                    sftp,
                    &mut status_message,
                )?;
            }
        }

        if let Some(msg) = status_message.take() {
            status_toast = Some(StatusToast::infer(msg));
        }
        if status_toast
            .as_ref()
            .is_some_and(|t| std::time::Instant::now() >= t.expires_at)
        {
            status_toast = None;
        }

        let targets: Vec<_> = cfg
            .nodes
            .iter()
            .map(|n| resolve_probe_target(&cfg, n))
            .collect();
        probe_mgr.schedule_missing(targets.clone());
        probe_mgr.poll_updates();

        let mut statuses: HashMap<usize, ProbeStatus> = HashMap::with_capacity(cfg.nodes.len());
        let mut latencies: HashMap<usize, u32> = HashMap::with_capacity(cfg.nodes.len());
        for (idx, target) in targets.iter().enumerate() {
            statuses.insert(idx + 1, probe_mgr.status_of(&target.key));
            if let Some(ms) = probe_mgr.latency_ms_of(&target.key) {
                latencies.insert(idx + 1, ms);
            }
        }

        if let Some(active_group) = list_state.group_filter.as_deref() {
            if !cfg.nodes.iter().any(|n| n.group == active_group) {
                list_state.group_filter = None;
            }
        }

        let visible = build_visible_nodes_in_group(
            &cfg.nodes,
            list_state.filter.as_str(),
            list_state.group_filter.as_deref(),
            list_state.sort_mode,
            &statuses,
        );
        let auto_expand = !list_state.filter.is_empty() || list_state.group_filter.is_some();
        let tree_rows = build_tree_rows(
            &visible,
            &statuses,
            &list_state.collapsed_groups,
            list_state.sort_mode,
            auto_expand,
        );

        if let Some(target_id) = list_state.pending_select_id.take() {
            if let Some(pos) = find_row_for_node(&tree_rows, target_id) {
                list_state.selected_idx = pos;
            }
        }
        if let Some(target_group) = list_state.pending_select_group.take() {
            if let Some(pos) = find_group_header_row(&tree_rows, &target_group) {
                list_state.selected_idx = pos;
            }
        }

        if tree_rows.is_empty() {
            list_state.selected_idx = 0;
            list_state.scroll_offset = 0;
        } else {
            list_state.selected_idx = list_state.selected_idx.min(tree_rows.len() - 1);
            let list_rows = terminal
                .size()
                .map(|s| s.height.saturating_sub(8) as usize)
                .unwrap_or(15)
                .max(1);
            if list_state.selected_idx < list_state.scroll_offset {
                list_state.scroll_offset = list_state.selected_idx;
            } else if list_state.selected_idx >= list_state.scroll_offset + list_rows {
                list_state.scroll_offset = list_state.selected_idx - list_rows + 1;
            }
        }

        let term_area = terminal
            .size()
            .map(|s| Rect::new(0, 0, s.width, s.height))
            .unwrap_or_else(|_| Rect::new(0, 0, 100, 30));
        let (p_size, s_size) = compute_terminal_pane_sizes(
            term_area,
            list_state.sidebar_visible,
            list_state.sidebar_width_pct,
            session_mgr.split_mode,
            session_mgr.tabs.len(),
        );
        session_mgr.resize_visible_tabs(p_size, s_size);

        let now_ts = current_unix_ts();
        let cfg_display = resolved.path.display().to_string();

        // 连接中时切换到 Connecting 视图，显示全屏覆盖层（窄屏或原生 PTY）
        let render_view = if active_auth.is_some() {
            AppView::AuthPrompt
        } else if list_state.connecting.is_some() {
            AppView::Connecting
        } else {
            view
        };

        terminal.draw(|f| {
            let ctx = RenderContext {
                view: render_view,
                visible: &visible,
                tree_rows: &tree_rows,
                selected_idx: list_state.selected_idx,
                scroll_offset: list_state.scroll_offset,
                sidebar_visible: list_state.sidebar_visible,
                sidebar_width_pct: list_state.sidebar_width_pct,
                filter_key: list_state.filter.as_str(),
                filter_cursor: list_state.filter.clamped_cursor(),
                group_filter: list_state.group_filter.as_deref(),
                searching: list_state.searching,
                delete_mode: list_state.delete_mode,
                sort_mode: list_state.sort_mode,
                theme: &theme,
                statuses: &statuses,
                history: &history,
                history_cursor,
                now_ts,
                theme_cursor,
                form: form.as_ref(),
                io_prompt: io_prompt.as_ref(),
                sessions: Some(&session_mgr),
                status_message: status_toast.as_ref().map(|t| t.text.as_str()),
                status_level: status_toast.as_ref().map(|t| t.level),
                total_nodes: cfg.nodes.len(),
                config_path: &cfg_display,
                cfg: &cfg,
                connecting: list_state.connecting.as_ref(),
                auth_prompt: active_auth.as_ref().map(|a| &a.modal),
                snippets: snippets.as_ref(),
                palette: palette.as_ref(),
                sftp: sftp_state.as_ref(),
                latencies: Some(&latencies),
                tunnels: tunnel_state.as_ref(),
            };
            render_app(f, &ctx);
        })?;

        if active_auth.is_none() {
            if let Ok(req) = auth_rx.try_recv() {
                active_auth = Some(ActiveAuthPrompt {
                    modal: AuthPromptModalState {
                        kind: req.kind,
                        input: TextInput::default(),
                        reveal_secret: false,
                    },
                    reply: req.reply,
                });
                view = AppView::AuthPrompt;
                continue;
            }
        }

        // 检查后台 SSH 连接任务结果，连接成功后无闪烁附加标签页或启动全屏会话
        while let Ok(msg) = conn_rx.try_recv() {
            if let Some(tab_id) = msg.tab_id {
                match msg.result {
                    Ok(chain) => {
                        let still_waiting = session_mgr
                            .tabs
                            .iter()
                            .any(|t| t.id == tab_id && matches!(t.status, TabStatus::Connecting));
                        if still_waiting {
                            let target_size =
                                session_mgr.tab_size_for_id(tab_id).unwrap_or((80, 24));
                            attach_tab_from_established(
                                &rt,
                                tab_id,
                                chain,
                                &msg.node,
                                target_size,
                                &history_path,
                                &mut history,
                                &mut probe_mgr,
                                &mut session_mgr,
                                &mut status_message,
                            );
                        }
                    }
                    Err(err) => {
                        if session_mgr.mark_tab_error(tab_id, err.to_string()) {
                            status_message = Some(format!("连接失败 ({}): {err}", msg.node.name));
                        }
                    }
                }
            } else {
                list_state.connecting = None;
                match msg.result {
                    Ok(chain) => {
                        let ts = current_unix_ts();
                        let _ =
                            record_connection(&history_path, &msg.node.name, &msg.node.host, ts);
                        history = load_recent_connections(&history_path, 10);
                        let probe_key = resolve_probe_target(&cfg, &msg.node).key;
                        probe_mgr.invalidate(&probe_key);

                        if msg.native_pty || term_area.width < 90 {
                            let _ = launch_ssh_from_established(
                                &rt,
                                &mut screen,
                                &mut terminal,
                                chain,
                                &msg.node,
                                &mut status_message,
                            );
                        } else {
                            let tab_id = session_mgr.allocate_id();
                            let ((cols, rows), _) = compute_terminal_pane_sizes(
                                term_area,
                                list_state.sidebar_visible,
                                list_state.sidebar_width_pct,
                                session_mgr.split_mode,
                                session_mgr.tabs.len() + 1,
                            );
                            session_mgr.add_connecting_tab(
                                tab_id,
                                msg.node.clone(),
                                cols,
                                rows,
                                rt.spawn(async {}).abort_handle(),
                            );
                            attach_tab_from_established(
                                &rt,
                                tab_id,
                                chain,
                                &msg.node,
                                (cols, rows),
                                &history_path,
                                &mut history,
                                &mut probe_mgr,
                                &mut session_mgr,
                                &mut status_message,
                            );
                        }
                    }
                    Err(err) => {
                        status_message = Some(format!("连接失败: {err}"));
                    }
                }
            }
            continue;
        }

        let poll_timeout = if active_auth.is_some()
            || list_state.connecting.is_some()
            || session_mgr.has_connecting_tabs()
            || view == AppView::Sftp
        {
            Duration::from_millis(50)
        } else if session_mgr.has_tabs() {
            Duration::from_millis(30)
        } else if probe_mgr.has_pending() {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(500)
        };
        if !event::poll(poll_timeout)? {
            continue;
        }
        let ev = event::read()?;
        if let Event::Mouse(mouse) = ev {
            if view == AppView::Sftp && active_auth.is_none() && list_state.connecting.is_none() {
                if let Some(sftp) = sftp_state.as_mut() {
                    handle_sftp_mouse(mouse, term_area, sftp);
                }
            } else if view == AppView::List
                && active_auth.is_none()
                && list_state.connecting.is_none()
            {
                let layout = compute_workspace_layout(
                    term_area,
                    list_state.sidebar_visible,
                    list_state.sidebar_width_pct,
                    Some(&session_mgr),
                );
                let action = handle_workspace_mouse_event(
                    mouse,
                    &layout,
                    &mut list_state,
                    &mut session_mgr,
                    &tree_rows,
                    &mut mouse_state,
                    &mut status_message,
                );
                match action {
                    MouseAction::Copied(text) => {
                        copy_to_clipboard(&text);
                        status_message =
                            Some(format!("已复制 {} 字符到剪贴板", text.chars().count()));
                    }
                    MouseAction::ConnectSelected => {
                        if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                            let cctx = ConnectCtx {
                                rt: &rt,
                                conn_tx: &conn_tx,
                                auth_tx: &auth_tx,
                                cfg: &cfg,
                                known_hosts_path: &known_hosts_path,
                                home: &home,
                            };
                            connect_or_focus_node(
                                &cctx,
                                &v.node,
                                term_area,
                                false,
                                false,
                                &mut list_state,
                                &mut session_mgr,
                                &mut status_message,
                            );
                        }
                    }
                    MouseAction::None => {}
                }
            }
            continue;
        }
        if let Event::Paste(pasted) = ev {
            let cleaned = pasted.trim_matches(&['\r', '\n'][..]);
            match view {
                AppView::AuthPrompt => {
                    if let Some(auth) = active_auth.as_mut() {
                        if matches!(
                            auth.modal.kind,
                            AuthPromptKind::Secret { .. } | AuthPromptKind::Text { .. }
                        ) {
                            auth.modal.input.insert_str(cleaned);
                        }
                    }
                }
                AppView::ImportMenu | AppView::ExportMenu => {
                    if let Some(io_state) = io_prompt.as_mut() {
                        match io_state.mode {
                            IoInputMode::ImportBase64 => {
                                let b64 = sanitize_base64_paste(&pasted);
                                insert_str_at_cursor(
                                    &mut io_state.input,
                                    &mut io_state.input_cursor,
                                    &b64,
                                );
                            }
                            IoInputMode::ImportFilePath
                            | IoInputMode::ImportSshConfigPath
                            | IoInputMode::ExportFilePath
                            | IoInputMode::ExportSshConfigPath => {
                                insert_str_at_cursor(
                                    &mut io_state.input,
                                    &mut io_state.input_cursor,
                                    cleaned,
                                );
                            }
                            _ => {}
                        }
                    }
                }
                AppView::Form => {
                    if let Some(f) = form.as_mut() {
                        if f.editing {
                            insert_str_at_cursor(&mut f.values[f.focused], &mut f.cursor, cleaned);
                        }
                    }
                }
                AppView::CommandPalette => {
                    if let Some(p) = palette.as_mut() {
                        p.input.insert_str(cleaned);
                        p.cursor = 0;
                    }
                }
                AppView::Snippets => {
                    if let Some(st) = snippets.as_mut() {
                        if let Some(draft) = st.adding.as_mut() {
                            if draft.editing_command {
                                draft.command.insert_str(cleaned);
                            } else {
                                draft.title.insert_str(cleaned);
                            }
                        } else if st.searching {
                            st.filter.insert_str(cleaned);
                            st.cursor = 0;
                        }
                    }
                }
                AppView::Sftp => {
                    if let Some(sftp) = sftp_state.as_mut() {
                        if let Some(prompt) = sftp.prompt.as_mut() {
                            prompt.input.insert_str(cleaned);
                        } else if sftp.searching {
                            sftp.filter.insert_str(cleaned);
                            sftp.local_cursor = 0;
                            sftp.remote_cursor = 0;
                        }
                    }
                }
                AppView::Tunnels => {
                    if let Some(ts) = tunnel_state.as_mut() {
                        if let Some(input) = ts.adding.as_mut() {
                            input.insert_str(cleaned);
                        }
                    }
                }
                AppView::List => match session_mgr.focus {
                    WorkspaceFocus::ComposeBar => {
                        session_mgr.compose_input.insert_str(cleaned);
                    }
                    WorkspaceFocus::Terminal if session_mgr.is_showing_terminal() => {
                        if let Some(tab) = session_mgr.focused_tab() {
                            let payload =
                                format_terminal_paste(&pasted, tab.screen.bracketed_paste);
                            session_mgr.send_bytes_to_focused(&payload);
                        }
                    }
                    _ => {
                        list_state.delete_mode = false;
                        list_state.searching = true;
                        list_state.filter.insert_str(cleaned);
                        list_state.selected_idx = 0;
                        list_state.scroll_offset = 0;
                    }
                },
                _ => {}
            }
            continue;
        }
        let Event::Key(key) = ev else {
            continue;
        };

        let effective_view = if active_auth.is_some() {
            AppView::AuthPrompt
        } else if list_state.connecting.is_some() {
            AppView::Connecting
        } else {
            view
        };

        let mut pending_cmd: Option<ListCommand> = None;
        match effective_view {
            AppView::AuthPrompt => {
                handle_auth_prompt_key(key, &mut active_auth, &mut view);
                if active_auth.is_none() {
                    if sftp_state.is_some() {
                        view = AppView::Sftp;
                    }
                    status_message = Some("已提交 SSH 认证响应".to_string());
                }
            }
            AppView::Connecting => {
                if key.code == KeyCode::Esc
                    || (key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c' | 'C')))
                {
                    if let Some(mut info) = list_state.connecting.take() {
                        if let Some(handle) = info.abort_handle.take() {
                            handle.abort();
                        }
                    }
                    status_message = Some("已取消连接".to_string());
                    view = AppView::List;
                }
            }
            AppView::Help => {
                view = AppView::List;
                continue;
            }
            AppView::Preview => match key.code {
                KeyCode::Enter => {
                    if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        view = AppView::List;
                        let cctx = ConnectCtx {
                            rt: &rt,
                            conn_tx: &conn_tx,
                            auth_tx: &auth_tx,
                            cfg: &cfg,
                            known_hosts_path: &known_hosts_path,
                            home: &home,
                        };
                        start_ssh_connect(
                            &cctx,
                            &v.node,
                            term_area,
                            false,
                            &mut list_state,
                            &mut session_mgr,
                            &mut status_message,
                        );
                    } else {
                        view = AppView::List;
                    }
                }
                KeyCode::Char('e' | 'E') => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法编辑".to_string());
                        view = AppView::List;
                    } else if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx)
                    {
                        form = Some(NodeFormState::from_node(v.original_id, &v.node));
                        view = AppView::Form;
                    }
                }
                KeyCode::Char('c' | 'C') => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法添加".to_string());
                        view = AppView::List;
                    } else if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx)
                    {
                        form = Some(NodeFormState::new_clone(&v.node));
                        view = AppView::Form;
                    }
                }
                KeyCode::Esc | KeyCode::Char('q' | 'Q' | 'p' | 'P' | ' ') => {
                    view = AppView::List;
                }
                _ => {}
            },
            AppView::History => match key.code {
                KeyCode::Up | KeyCode::Char('k') if !history.is_empty() => {
                    history_cursor = if history_cursor == 0 {
                        history.len() - 1
                    } else {
                        history_cursor - 1
                    };
                }
                KeyCode::Down | KeyCode::Char('j') if !history.is_empty() => {
                    history_cursor = (history_cursor + 1) % history.len();
                }
                KeyCode::Enter => {
                    if let Some(entry) = history.get(history_cursor).cloned() {
                        if let Some(target_node) = resolve_history_node(&cfg, &entry).cloned() {
                            view = AppView::List;
                            let cctx = ConnectCtx {
                                rt: &rt,
                                conn_tx: &conn_tx,
                                auth_tx: &auth_tx,
                                cfg: &cfg,
                                known_hosts_path: &known_hosts_path,
                                home: &home,
                            };
                            start_ssh_connect(
                                &cctx,
                                &target_node,
                                term_area,
                                false,
                                &mut list_state,
                                &mut session_mgr,
                                &mut status_message,
                            );
                        } else {
                            status_message = Some(format!(
                                "历史节点 '{}' ({}) 已不在当前配置中",
                                entry.name, entry.host
                            ));
                            view = AppView::List;
                        }
                    } else {
                        view = AppView::List;
                    }
                }
                KeyCode::Esc | KeyCode::Char('q' | 'Q' | 'r' | 'R') => {
                    view = AppView::List;
                }
                _ => {}
            },
            AppView::ThemePicker => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    theme_cursor = if theme_cursor == 0 {
                        THEME_NAMES.len() - 1
                    } else {
                        theme_cursor - 1
                    };
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    theme_cursor = (theme_cursor + 1) % THEME_NAMES.len();
                }
                KeyCode::Enter => {
                    let chosen = THEME_NAMES[theme_cursor];
                    if let Some(p) = ThemePalette::by_name(chosen) {
                        theme = p;
                        if resolved.read_only || save_theme(&resolved.path, chosen).is_err() {
                            status_message =
                                Some(format!("主题已切换为: {}（只读模式未持久化）", theme.label));
                        } else {
                            status_message = Some(format!("主题已切换为: {}", theme.label));
                        }
                    }
                    view = AppView::List;
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    theme_cursor = theme.index();
                    view = AppView::List;
                }
                _ => {}
            },
            AppView::Form => {
                handle_form_key(
                    key,
                    &mut form,
                    &mut view,
                    &resolved,
                    &home,
                    &mut raw_yaml,
                    &mut cfg,
                    &mut probe_mgr,
                    &mut mutation_state,
                    &mut list_state.pending_select_id,
                    &mut status_message,
                );
            }
            AppView::ExportMenu | AppView::ImportMenu => {
                handle_io_key(
                    key,
                    &mut io_prompt,
                    &mut view,
                    &resolved,
                    &home,
                    &mut raw_yaml,
                    &mut cfg,
                    &mut probe_mgr,
                    &mut mutation_state,
                    &mut status_message,
                );
            }
            AppView::Snippets => {
                if let Some(state) = snippets.as_mut() {
                    handle_snippets_key(
                        key,
                        state,
                        &mut view,
                        &mut session_mgr,
                        &mut status_message,
                    );
                } else {
                    view = AppView::List;
                }
                continue;
            }
            AppView::Sftp => {
                if let Some(state) = sftp_state.as_mut() {
                    handle_sftp_key(key, state, &mut view, &mut status_message);
                    if view != AppView::Sftp {
                        sftp_state = None;
                    }
                } else {
                    view = AppView::List;
                }
                continue;
            }
            AppView::Tunnels => {
                if let Some(state) = tunnel_state.as_mut() {
                    handle_tunnels_key(
                        key,
                        state,
                        &mut view,
                        &rt,
                        &resolved,
                        &mut raw_yaml,
                        &mut cfg,
                        &mut session_mgr,
                        &mut status_message,
                    );
                    if view != AppView::Tunnels {
                        tunnel_state = None;
                    }
                } else {
                    view = AppView::List;
                }
                continue;
            }
            AppView::CommandPalette => {
                let action = if let Some(state) = palette.as_mut() {
                    handle_command_palette_key(key, state, &mut view)
                } else {
                    view = AppView::List;
                    None
                };
                if view != AppView::CommandPalette {
                    palette = None;
                }
                let Some(action) = action else {
                    continue;
                };
                let mapped_cmd: Option<ListCommand> = match action {
                    PaletteAction::AddNode => Some(ListCommand::OpenAdd),
                    PaletteAction::EditSelected => Some(ListCommand::OpenEdit),
                    PaletteAction::CloneSelected => Some(ListCommand::OpenClone),
                    PaletteAction::PreviewSelected => Some(ListCommand::OpenPreview),
                    PaletteAction::ConnectSelected => Some(ListCommand::ConnectSelected),
                    PaletteAction::ConnectNewTabSelected => {
                        Some(ListCommand::ConnectNewTabSelected)
                    }
                    PaletteAction::OpenHistory => Some(ListCommand::OpenHistory),
                    PaletteAction::OpenThemePicker => Some(ListCommand::OpenThemePicker),
                    PaletteAction::ExportConfig => Some(ListCommand::OpenExport),
                    PaletteAction::ImportConfig => Some(ListCommand::OpenImport),
                    PaletteAction::OpenHelp => Some(ListCommand::OpenHelp),
                    PaletteAction::RefreshProbe => Some(ListCommand::RefreshProbes),
                    PaletteAction::OpenSnippets => {
                        snippets = Some(load_snippets_for_config(&resolved.path));
                        view = AppView::Snippets;
                        None
                    }
                    PaletteAction::OpenTunnels => {
                        open_tunnels_modal(
                            &rt,
                            &cfg,
                            &session_mgr,
                            &mut tunnel_state,
                            &mut view,
                            &mut status_message,
                        );
                        None
                    }
                    PaletteAction::OpenSftp => {
                        let cctx = ConnectCtx {
                            rt: &rt,
                            conn_tx: &conn_tx,
                            auth_tx: &auth_tx,
                            cfg: &cfg,
                            known_hosts_path: &known_hosts_path,
                            home: &home,
                        };
                        let sel_node = visible_node_at_row(&tree_rows, list_state.selected_idx)
                            .map(|v| &v.node);
                        open_sftp_workspace(
                            &cctx,
                            sel_node,
                            &session_mgr,
                            &mut sftp_state,
                            &mut view,
                            &mut status_message,
                        );
                        None
                    }
                    PaletteAction::ToggleSplitMode => {
                        workspace_toggle_split(&mut session_mgr, &mut status_message);
                        None
                    }
                    PaletteAction::SwapSplitPanes => {
                        workspace_swap_panes(&mut session_mgr, &mut status_message);
                        None
                    }
                    PaletteAction::ToggleSidebar => {
                        workspace_toggle_sidebar(
                            &mut list_state,
                            &mut session_mgr,
                            &mut status_message,
                        );
                        None
                    }
                    PaletteAction::WidenSidebar => {
                        workspace_resize_sidebar(&mut list_state, 3, &mut status_message);
                        None
                    }
                    PaletteAction::NarrowSidebar => {
                        workspace_resize_sidebar(&mut list_state, -3, &mut status_message);
                        None
                    }
                    PaletteAction::ResetSidebarWidth => {
                        list_state.sidebar_width_pct = SIDEBAR_WIDTH_DEFAULT_PCT;
                        status_message = Some(format!(
                            "已重置左侧会话树宽度: {SIDEBAR_WIDTH_DEFAULT_PCT}%"
                        ));
                        None
                    }
                    PaletteAction::ToggleComposeBar => {
                        workspace_toggle_compose(&mut session_mgr, &mut status_message);
                        None
                    }
                    PaletteAction::ToggleMouseCapture => {
                        workspace_toggle_mouse(&mut list_state, &mut status_message);
                        None
                    }
                    PaletteAction::ToggleCopyMode => {
                        if session_mgr.is_showing_terminal() {
                            if let Some(tab) = session_mgr.focused_tab_mut() {
                                tab.screen.enter_copy_mode(false);
                                session_mgr.focus = WorkspaceFocus::Terminal;
                                status_message = Some(
                                    "已进入终端选区复制模式 (Space/v 选区, y/Enter 复制, ESC 退出)"
                                        .to_string(),
                                );
                            }
                        } else {
                            status_message = Some("请先打开至少一个会话标签页".to_string());
                        }
                        None
                    }
                    PaletteAction::SaveTerminalLog => {
                        if let Some(tab) = session_mgr.focused_tab() {
                            let log_dir = home.join(".cache").join("ssh-manager");
                            match save_terminal_log_in_dir(
                                &tab.screen,
                                &tab.node.name,
                                &log_dir,
                                current_unix_ts(),
                            ) {
                                Ok(path) => {
                                    status_message =
                                        Some(format!("终端日志已保存: {}", path.display()));
                                }
                                Err(e) => {
                                    status_message = Some(format!("保存日志失败: {e}"));
                                }
                            }
                        } else {
                            status_message = Some("请先打开至少一个会话标签页".to_string());
                        }
                        None
                    }
                    PaletteAction::ReconnectTab => {
                        if let Some(tab) = session_mgr.focused_tab() {
                            let tab_id = tab.id;
                            let node = tab.node.clone();
                            let is_connecting = matches!(tab.status, TabStatus::Connecting);
                            let is_active = matches!(tab.status, TabStatus::Active);
                            if is_connecting {
                                status_message =
                                    Some(format!("{} 正在连接中 (按 ESC 取消)", node.name));
                            } else {
                                if is_active {
                                    let _ = tab.cmd_tx.send(SessionCmd::Close);
                                }
                                let cctx = ConnectCtx {
                                    rt: &rt,
                                    conn_tx: &conn_tx,
                                    auth_tx: &auth_tx,
                                    cfg: &cfg,
                                    known_hosts_path: &known_hosts_path,
                                    home: &home,
                                };
                                reconnect_tab_by_id(
                                    &cctx,
                                    tab_id,
                                    &node,
                                    &mut session_mgr,
                                    &mut status_message,
                                );
                            }
                        } else {
                            status_message = Some("当前没有选中的会话标签页".to_string());
                        }
                        None
                    }
                    PaletteAction::ToggleAutoReconnect => {
                        if let Some((name, enabled)) = session_mgr.toggle_focused_auto_reconnect() {
                            status_message = Some(format!(
                                "已{} {} 的断线自动重连",
                                if enabled { "开启" } else { "关闭" },
                                name
                            ));
                        } else {
                            status_message = Some("请先打开至少一个会话标签页".to_string());
                        }
                        None
                    }
                };
                if let Some(cmd) = mapped_cmd {
                    pending_cmd = Some(cmd);
                } else {
                    continue;
                }
            }
            AppView::List => {
                let in_terminal = session_mgr.focus == WorkspaceFocus::Terminal
                    && session_mgr.is_showing_terminal();
                let open_palette = (key.modifiers.contains(KeyModifiers::ALT)
                    && matches!(key.code, KeyCode::Char('k' | 'K')))
                    || (!in_terminal
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('p' | 'P')));
                if open_palette {
                    palette = Some(CommandPaletteState::new());
                    view = AppView::CommandPalette;
                    continue;
                }
                if key.code == KeyCode::F(11)
                    || (key.modifiers.contains(KeyModifiers::ALT)
                        && matches!(key.code, KeyCode::Char('f' | 'F')))
                {
                    let cctx = ConnectCtx {
                        rt: &rt,
                        conn_tx: &conn_tx,
                        auth_tx: &auth_tx,
                        cfg: &cfg,
                        known_hosts_path: &known_hosts_path,
                        home: &home,
                    };
                    let sel_node =
                        visible_node_at_row(&tree_rows, list_state.selected_idx).map(|v| &v.node);
                    open_sftp_workspace(
                        &cctx,
                        sel_node,
                        &session_mgr,
                        &mut sftp_state,
                        &mut view,
                        &mut status_message,
                    );
                    continue;
                }
                if key.code == KeyCode::F(9)
                    || (key.modifiers.contains(KeyModifiers::ALT)
                        && matches!(key.code, KeyCode::Char('s' | 'S')))
                {
                    snippets = Some(load_snippets_for_config(&resolved.path));
                    view = AppView::Snippets;
                    continue;
                }
                if key.modifiers.contains(KeyModifiers::ALT)
                    && matches!(key.code, KeyCode::Char('t' | 'T'))
                {
                    open_tunnels_modal(
                        &rt,
                        &cfg,
                        &session_mgr,
                        &mut tunnel_state,
                        &mut view,
                        &mut status_message,
                    );
                    continue;
                }
                if handle_workspace_global_key(
                    key,
                    &mut list_state,
                    &mut session_mgr,
                    &mut status_message,
                ) {
                    continue;
                }

                if session_mgr.focus == WorkspaceFocus::ComposeBar {
                    match key.code {
                        KeyCode::Esc => {
                            session_mgr.focus = if session_mgr.is_showing_terminal() {
                                WorkspaceFocus::Terminal
                            } else {
                                WorkspaceFocus::Sidebar
                            };
                        }
                        KeyCode::Enter => {
                            let cmd_text = session_mgr.compose_input.as_str().trim().to_string();
                            if !cmd_text.is_empty() {
                                let sent = session_mgr.broadcast_command(&cmd_text);
                                session_mgr.compose_input.clear();
                                status_message = Some(format!("已广播命令到 {sent} 个活跃会话"));
                            }
                        }
                        _ => {
                            session_mgr.compose_input.handle_edit_key(key);
                        }
                    }
                    continue;
                }

                if session_mgr.focus == WorkspaceFocus::Terminal
                    && session_mgr.is_showing_terminal()
                {
                    let tab_name = session_mgr
                        .focused_tab()
                        .map(|t| t.node.name.clone())
                        .unwrap_or_else(|| "session".to_string());
                    if let Some(tab) = session_mgr.focused_tab_mut() {
                        if let Some(action) =
                            handle_terminal_copy_or_scroll_key(&mut tab.screen, key)
                        {
                            match action {
                                TerminalCopyAction::Copied(text) => {
                                    copy_to_clipboard(&text);
                                    status_message = Some(format!(
                                        "已复制 {} 字符到剪贴板",
                                        text.chars().count()
                                    ));
                                }
                                TerminalCopyAction::SaveLog => {
                                    let log_dir = home.join(".cache").join("ssh-manager");
                                    let ts = current_unix_ts();
                                    match save_terminal_log_in_dir(
                                        &tab.screen,
                                        &tab_name,
                                        &log_dir,
                                        ts,
                                    ) {
                                        Ok(path) => {
                                            status_message =
                                                Some(format!("终端日志已保存: {}", path.display()));
                                        }
                                        Err(e) => {
                                            status_message = Some(format!("保存日志失败: {e}"));
                                        }
                                    }
                                }
                                TerminalCopyAction::Exited => {
                                    status_message = Some("已退出终端复制/搜索模式".to_string());
                                }
                                TerminalCopyAction::None => {}
                            }
                            continue;
                        }
                    }

                    if key.modifiers.contains(KeyModifiers::ALT)
                        && matches!(key.code, KeyCode::Char('r' | 'R'))
                    {
                        if let Some(tab) = session_mgr.focused_tab() {
                            let tab_id = tab.id;
                            let node = tab.node.clone();
                            match tab.status {
                                TabStatus::Connecting => {
                                    status_message =
                                        Some(format!("{} 正在连接中 (按 ESC 取消)", node.name));
                                }
                                TabStatus::Active => {
                                    let _ = tab.cmd_tx.send(SessionCmd::Close);
                                    let cctx = ConnectCtx {
                                        rt: &rt,
                                        conn_tx: &conn_tx,
                                        auth_tx: &auth_tx,
                                        cfg: &cfg,
                                        known_hosts_path: &known_hosts_path,
                                        home: &home,
                                    };
                                    reconnect_tab_by_id(
                                        &cctx,
                                        tab_id,
                                        &node,
                                        &mut session_mgr,
                                        &mut status_message,
                                    );
                                }
                                TabStatus::Exited(_) | TabStatus::Error(_) => {
                                    let cctx = ConnectCtx {
                                        rt: &rt,
                                        conn_tx: &conn_tx,
                                        auth_tx: &auth_tx,
                                        cfg: &cfg,
                                        known_hosts_path: &known_hosts_path,
                                        home: &home,
                                    };
                                    reconnect_tab_by_id(
                                        &cctx,
                                        tab_id,
                                        &node,
                                        &mut session_mgr,
                                        &mut status_message,
                                    );
                                }
                            }
                        }
                        continue;
                    }

                    let tab_info = session_mgr
                        .focused_tab()
                        .map(|t| (t.id, t.node.clone(), t.status.clone(), t.has_connected));
                    match tab_info {
                        Some((_, _, TabStatus::Active, _)) => {
                            if let Some(tab) = session_mgr.focused_tab_mut() {
                                tab.screen.reset_view_scroll();
                            }
                            let app_cursor = session_mgr
                                .focused_tab()
                                .is_some_and(|t| t.screen.application_cursor_keys);
                            let bytes = encode_key_event(key, app_cursor);
                            session_mgr.send_bytes_to_focused(&bytes);
                        }
                        Some((tab_id, node, TabStatus::Connecting, has_connected)) => {
                            if key.code == KeyCode::Esc {
                                if has_connected {
                                    session_mgr.cancel_reconnect_schedule(tab_id);
                                    status_message = Some(format!("已取消重连: {}", node.name));
                                } else if let Some(closed) = session_mgr.close_focused_tab() {
                                    status_message = Some(format!("已取消连接: {closed}"));
                                }
                            }
                        }
                        Some((tab_id, node, TabStatus::Exited(_) | TabStatus::Error(_), _)) => {
                            match key.code {
                                KeyCode::Enter | KeyCode::Char('r' | 'R') => {
                                    let cctx = ConnectCtx {
                                        rt: &rt,
                                        conn_tx: &conn_tx,
                                        auth_tx: &auth_tx,
                                        cfg: &cfg,
                                        known_hosts_path: &known_hosts_path,
                                        home: &home,
                                    };
                                    reconnect_tab_by_id(
                                        &cctx,
                                        tab_id,
                                        &node,
                                        &mut session_mgr,
                                        &mut status_message,
                                    );
                                }
                                KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
                                    if let Some(closed) = session_mgr.close_focused_tab() {
                                        status_message = Some(format!("已关闭标签页: {closed}"));
                                    }
                                }
                                _ => {}
                            }
                        }
                        None => {
                            session_mgr.focus = WorkspaceFocus::Sidebar;
                        }
                    }
                    continue;
                }

                let (cmd, msg) = handle_list_key_event(&mut list_state, key, &tree_rows);
                if msg.is_some() {
                    status_message = msg;
                }
                pending_cmd = Some(cmd);
            }
        }

        if let Some(cmd) = pending_cmd {
            match cmd {
                ListCommand::None => {}
                ListCommand::Quit => {
                    if !resolved.read_only {
                        let _ =
                            save_sidebar_width_pct(&resolved.path, list_state.sidebar_width_pct);
                    }
                    return Ok(0);
                }
                ListCommand::RefreshProbes => {
                    probe_mgr.clear();
                }
                ListCommand::CycleGroup(forward) => {
                    list_state.group_filter =
                        cycle_group_filter(&cfg.nodes, list_state.group_filter.as_deref(), forward);
                    list_state.selected_idx = 0;
                    list_state.scroll_offset = 0;
                    status_message = Some(match list_state.group_filter.as_deref() {
                        Some(g) => format!("筛选分组: {g}"),
                        None => "显示全部分组".to_string(),
                    });
                }
                ListCommand::ConnectSelected => {
                    if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        let cctx = ConnectCtx {
                            rt: &rt,
                            conn_tx: &conn_tx,
                            auth_tx: &auth_tx,
                            cfg: &cfg,
                            known_hosts_path: &known_hosts_path,
                            home: &home,
                        };
                        connect_or_focus_node(
                            &cctx,
                            &v.node,
                            term_area,
                            false,
                            false,
                            &mut list_state,
                            &mut session_mgr,
                            &mut status_message,
                        );
                    }
                }
                ListCommand::ConnectNewTabSelected => {
                    if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        let cctx = ConnectCtx {
                            rt: &rt,
                            conn_tx: &conn_tx,
                            auth_tx: &auth_tx,
                            cfg: &cfg,
                            known_hosts_path: &known_hosts_path,
                            home: &home,
                        };
                        connect_or_focus_node(
                            &cctx,
                            &v.node,
                            term_area,
                            false,
                            true,
                            &mut list_state,
                            &mut session_mgr,
                            &mut status_message,
                        );
                    }
                }
                ListCommand::ConnectNativeSelected => {
                    if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        let cctx = ConnectCtx {
                            rt: &rt,
                            conn_tx: &conn_tx,
                            auth_tx: &auth_tx,
                            cfg: &cfg,
                            known_hosts_path: &known_hosts_path,
                            home: &home,
                        };
                        connect_or_focus_node(
                            &cctx,
                            &v.node,
                            term_area,
                            true,
                            true,
                            &mut list_state,
                            &mut session_mgr,
                            &mut status_message,
                        );
                    }
                }
                ListCommand::ConnectIndex(idx) => {
                    if let Some(v) = nth_shortcut_node(&tree_rows, idx) {
                        let cctx = ConnectCtx {
                            rt: &rt,
                            conn_tx: &conn_tx,
                            auth_tx: &auth_tx,
                            cfg: &cfg,
                            known_hosts_path: &known_hosts_path,
                            home: &home,
                        };
                        connect_or_focus_node(
                            &cctx,
                            &v.node,
                            term_area,
                            false,
                            false,
                            &mut list_state,
                            &mut session_mgr,
                            &mut status_message,
                        );
                    }
                }
                ListCommand::DeleteSelected => {
                    if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        if resolved.read_only {
                            status_message = Some("只读配置无法删除".to_string());
                        } else {
                            let _ = backup_config(&resolved.path);
                            let prev_snapshot = raw_yaml.clone();
                            match delete_node_preserving_comments(&raw_yaml, v.original_id) {
                                Ok(updated) => match fs::write(&resolved.path, &updated) {
                                    Ok(()) => {
                                        let _ = enforce_permissions_600(&resolved.path);
                                        mutation_state.record_delete_snapshot(prev_snapshot);
                                        raw_yaml = updated;
                                        cfg = parse_config_str(&raw_yaml).unwrap_or_default();
                                        probe_mgr.clear();
                                        status_message = Some(format!(
                                            "已删除节点: {} (按 u 撤销)",
                                            v.node.name
                                        ));
                                    }
                                    Err(e) => {
                                        status_message = Some(format!("写入失败: {e}"));
                                    }
                                },
                                Err(e) => {
                                    status_message = Some(format!("删除失败: {e}"));
                                }
                            }
                            list_state.delete_mode = false;
                        }
                    }
                }
                ListCommand::UndoDelete => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法撤销".to_string());
                    } else if let Some(prev_yaml) = mutation_state.take_undo() {
                        let _ = backup_config(&resolved.path);
                        match fs::write(&resolved.path, &prev_yaml) {
                            Ok(()) => {
                                let _ = enforce_permissions_600(&resolved.path);
                                raw_yaml = prev_yaml;
                                cfg = parse_config_str(&raw_yaml)?;
                                probe_mgr.clear();
                                status_message = Some("已撤销上次删除".to_string());
                            }
                            Err(e) => {
                                status_message = Some(format!("撤销写入失败: {e}"));
                            }
                        }
                    } else {
                        status_message = Some("没有可撤销的删除操作".to_string());
                    }
                }
                ListCommand::OpenAdd => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法添加".to_string());
                    } else {
                        form = Some(NodeFormState::new_add());
                        view = AppView::Form;
                    }
                }
                ListCommand::OpenEdit => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法编辑".to_string());
                    } else if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx)
                    {
                        form = Some(NodeFormState::from_node(v.original_id, &v.node));
                        view = AppView::Form;
                    } else {
                        status_message = Some("请先选中具体节点再编辑".to_string());
                    }
                }
                ListCommand::OpenClone => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法克隆".to_string());
                    } else if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx)
                    {
                        form = Some(NodeFormState::new_clone(&v.node));
                        view = AppView::Form;
                    } else {
                        status_message = Some("请先选中具体节点再克隆".to_string());
                    }
                }
                ListCommand::OpenPreview => {
                    if visible_node_at_row(&tree_rows, list_state.selected_idx).is_some() {
                        view = AppView::Preview;
                    }
                }
                ListCommand::OpenHistory => {
                    history_cursor = 0;
                    view = AppView::History;
                }
                ListCommand::OpenThemePicker => {
                    theme_cursor = theme.index();
                    view = AppView::ThemePicker;
                }
                ListCommand::OpenHelp => {
                    view = AppView::Help;
                }
                ListCommand::OpenExport => {
                    io_prompt = Some(open_export_prompt());
                    view = AppView::ExportMenu;
                }
                ListCommand::OpenImport => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法导入".to_string());
                    } else {
                        io_prompt = Some(open_import_prompt());
                        view = AppView::ImportMenu;
                    }
                }
            }
        }
    }
}

/// Connect to `node` or jump to its already-open active tab unless `force_new_tab` is set.
#[allow(clippy::too_many_arguments)]
fn connect_or_focus_node(
    cctx: &ConnectCtx<'_>,
    node: &Node,
    term_area: Rect,
    native_pty: bool,
    force_new_tab: bool,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    if !native_pty && !force_new_tab && term_area.width >= 90 {
        if let Some(tab_idx) = session_mgr.find_active_tab_for_node(node) {
            session_mgr.select_tab(tab_idx);
            *status_message = Some(format!(
                "已切换到活跃标签页 #{} (Shift+Enter 新开独立会话)",
                tab_idx + 1
            ));
            return;
        }
    }
    start_ssh_connect(
        cctx,
        node,
        term_area,
        native_pty,
        list_state,
        session_mgr,
        status_message,
    );
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn pane_for_point(layout: &WorkspaceLayout, col: u16, row: u16) -> Option<(SplitPane, Rect)> {
    if let Some(r) = layout.primary_pane {
        if rect_contains(r, col, row) {
            return Some((SplitPane::Primary, r));
        }
    }
    if let Some(r) = layout.secondary_pane {
        if rect_contains(r, col, row) {
            return Some((SplitPane::Secondary, r));
        }
    }
    None
}

fn tab_index_for_pane(session_mgr: &SessionManager, pane: SplitPane) -> Option<usize> {
    if session_mgr.tabs.is_empty() {
        return None;
    }
    let idx = match (session_mgr.split_mode, pane) {
        (SplitMode::Single, _) | (_, SplitPane::Primary) => session_mgr.active_tab,
        (_, SplitPane::Secondary) => session_mgr.secondary_tab,
    };
    Some(idx.min(session_mgr.tabs.len() - 1))
}

/// Handle mouse click, double-click, wheel scroll, and terminal drag selection inside `AppView::List`.
pub fn handle_workspace_mouse_event(
    mouse: MouseEvent,
    layout: &WorkspaceLayout,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    tree_rows: &[TreeRow],
    mouse_state: &mut MouseInteractionState,
    status_message: &mut Option<String>,
) -> MouseAction {
    let col = mouse.column;
    let row = mouse.row;

    if !mouse_state.resizing_sidebar
        && mouse_state.drag_pane.is_none()
        && !mouse.modifiers.contains(KeyModifiers::SHIFT)
    {
        if let Some((pane, pane_rect)) = pane_for_point(layout, col, row) {
            let inner_x0 = pane_rect.x.saturating_add(1);
            let inner_y0 = pane_rect.y.saturating_add(1);
            let inner_x1 = pane_rect
                .x
                .saturating_add(pane_rect.width)
                .saturating_sub(1);
            let inner_y1 = pane_rect
                .y
                .saturating_add(pane_rect.height)
                .saturating_sub(1);
            if col >= inner_x0 && col < inner_x1 && row >= inner_y0 && row < inner_y1 {
                if let Some(tab_idx) = tab_index_for_pane(session_mgr, pane) {
                    let should_forward = session_mgr.tabs.get(tab_idx).is_some_and(|tab| {
                        tab.status == TabStatus::Active
                            && tab.screen.copy_mode.is_none()
                            && tab.screen.wants_mouse_reporting()
                    });
                    if should_forward {
                        if matches!(mouse.kind, MouseEventKind::Down(_)) {
                            session_mgr.active_pane = pane;
                            session_mgr.focus = WorkspaceFocus::Terminal;
                            if let Some(tab) = session_mgr.tabs.get_mut(tab_idx) {
                                tab.unread = false;
                            }
                        }
                        if let Some(tab) = session_mgr.tabs.get(tab_idx) {
                            if let Some(bytes) = tab.screen.encode_mouse_event(
                                mouse.kind,
                                mouse.modifiers,
                                col - inner_x0,
                                row - inner_y0,
                            ) {
                                let _ = tab.cmd_tx.send(SessionCmd::Data(bytes));
                                return MouseAction::None;
                            }
                        }
                    }
                }
            }
        }
    }

    match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
            if layout
                .sidebar_inner
                .is_some_and(|r| rect_contains(r, col, row))
            {
                session_mgr.focus = WorkspaceFocus::Sidebar;
                if up {
                    list_state.selected_idx = list_state.selected_idx.saturating_sub(1);
                } else if !tree_rows.is_empty() {
                    list_state.selected_idx =
                        (list_state.selected_idx + 1).min(tree_rows.len() - 1);
                }
                return MouseAction::None;
            }
            if let Some((pane, _)) = pane_for_point(layout, col, row) {
                session_mgr.active_pane = pane;
                session_mgr.focus = WorkspaceFocus::Terminal;
                if let Some(tab_idx) = tab_index_for_pane(session_mgr, pane) {
                    if let Some(tab) = session_mgr.tabs.get_mut(tab_idx) {
                        if up {
                            tab.screen.scroll_up_view(3);
                        } else {
                            tab.screen.scroll_down_view(3);
                        }
                    }
                }
            }
            MouseAction::None
        }
        MouseEventKind::Down(MouseButton::Middle) => {
            if let Some(tb) = layout.tab_bar {
                if rect_contains(tb, col, row) {
                    for &(x0, x1, target) in &layout.tab_hitboxes {
                        if col >= x0 && col < x1 {
                            if let Some(idx) = target {
                                if let Some(closed) = session_mgr.close_tab_at(idx) {
                                    *status_message = Some(format!("已关闭标签页: {closed}"));
                                }
                            }
                            break;
                        }
                    }
                }
            }
            MouseAction::None
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(sb) = layout.sidebar {
                let in_vertical_band = row >= sb.y && row < sb.y + sb.height;
                let has_right_split = layout.right.x >= sb.x.saturating_add(sb.width);
                let on_right_edge = col == sb.x + sb.width.saturating_sub(1)
                    || (col == layout.right.x
                        && !layout.tab_bar.is_some_and(|tb| rect_contains(tb, col, row)));
                if has_right_split && in_vertical_band && on_right_edge {
                    mouse_state.resizing_sidebar = true;
                    mouse_state.drag_pane = None;
                    mouse_state.drag_anchor = None;
                    return MouseAction::None;
                }
            }

            if let Some(tb) = layout.tab_bar {
                if rect_contains(tb, col, row) {
                    for &(x0, x1, target) in &layout.tab_hitboxes {
                        if col >= x0 && col < x1 {
                            match target {
                                None => {
                                    session_mgr.show_inspector = !session_mgr.show_inspector;
                                    session_mgr.focus = if session_mgr.show_inspector {
                                        WorkspaceFocus::Sidebar
                                    } else {
                                        WorkspaceFocus::Terminal
                                    };
                                }
                                Some(idx) => {
                                    session_mgr.select_tab(idx);
                                }
                            }
                            break;
                        }
                    }
                    return MouseAction::None;
                }
            }

            if let Some(sb_inner) = layout.sidebar_inner {
                if rect_contains(sb_inner, col, row) {
                    session_mgr.focus = WorkspaceFocus::Sidebar;
                    let clicked = list_state.scroll_offset + usize::from(row - sb_inner.y);
                    if clicked < tree_rows.len() {
                        list_state.selected_idx = clicked;
                        if let Some(TreeRow::GroupHeader {
                            group, collapsed, ..
                        }) = tree_rows.get(clicked)
                        {
                            if *collapsed {
                                list_state.collapsed_groups.remove(group);
                            } else {
                                list_state.collapsed_groups.insert(group.clone());
                            }
                            mouse_state.last_sidebar_click = None;
                        } else {
                            let now = std::time::Instant::now();
                            let is_double = mouse_state.last_sidebar_click.is_some_and(
                                |(prev_idx, prev_at)| {
                                    prev_idx == clicked
                                        && now.duration_since(prev_at) <= Duration::from_millis(400)
                                },
                            );
                            if is_double {
                                mouse_state.last_sidebar_click = None;
                                return MouseAction::ConnectSelected;
                            }
                            mouse_state.last_sidebar_click = Some((clicked, now));
                        }
                    }
                    return MouseAction::None;
                }
            }

            if let Some((pane, pane_rect)) = pane_for_point(layout, col, row) {
                session_mgr.active_pane = pane;
                session_mgr.focus = WorkspaceFocus::Terminal;
                let inner_x0 = pane_rect.x.saturating_add(1);
                let inner_y0 = pane_rect.y.saturating_add(1);
                let inner_x1 = pane_rect
                    .x
                    .saturating_add(pane_rect.width)
                    .saturating_sub(1);
                let inner_y1 = pane_rect
                    .y
                    .saturating_add(pane_rect.height)
                    .saturating_sub(1);
                if col >= inner_x0 && col < inner_x1 && row >= inner_y0 && row < inner_y1 {
                    if let Some(tab_idx) = tab_index_for_pane(session_mgr, pane) {
                        if let Some(tab) = session_mgr.tabs.get_mut(tab_idx) {
                            tab.unread = false;
                            if let Some(pos) = tab
                                .screen
                                .viewport_cell_to_abs(col - inner_x0, row - inner_y0)
                            {
                                mouse_state.drag_pane = Some(pane);
                                mouse_state.drag_anchor = Some(pos);
                            }
                        }
                    }
                }
            }
            MouseAction::None
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if mouse_state.resizing_sidebar {
                let total_w = u32::from(layout.total_width.max(1));
                let desired_cols = u32::from(col.saturating_add(1));
                let new_pct = ((desired_cols * 100) / total_w).clamp(
                    u32::from(SIDEBAR_WIDTH_MIN_PCT),
                    u32::from(SIDEBAR_WIDTH_MAX_PCT),
                ) as u16;
                list_state.sidebar_width_pct = new_pct;
                let cols = compute_sidebar_width(layout.total_width, new_pct);
                *status_message = Some(format!("左侧会话树宽度: {new_pct}% ({cols} 列)"));
                return MouseAction::None;
            }
            if let Some(pane) = mouse_state.drag_pane {
                if let Some(anchor) = mouse_state.drag_anchor {
                    let pane_rect = match pane {
                        SplitPane::Primary => layout.primary_pane,
                        SplitPane::Secondary => layout.secondary_pane,
                    };
                    if let Some(pr) = pane_rect {
                        let inner_x0 = pr.x.saturating_add(1);
                        let inner_y0 = pr.y.saturating_add(1);
                        let max_col = pr.width.saturating_sub(3);
                        let max_row = pr.height.saturating_sub(3);
                        let rel_col = col.saturating_sub(inner_x0).min(max_col);
                        let rel_row = row.saturating_sub(inner_y0).min(max_row);
                        if let Some(tab_idx) = tab_index_for_pane(session_mgr, pane) {
                            if let Some(tab) = session_mgr.tabs.get_mut(tab_idx) {
                                if let Some(cur) = tab.screen.viewport_cell_to_abs(rel_col, rel_row)
                                {
                                    tab.screen.set_mouse_selection(anchor, cur);
                                }
                            }
                        }
                    }
                }
            }
            MouseAction::None
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if mouse_state.resizing_sidebar {
                mouse_state.resizing_sidebar = false;
                return MouseAction::None;
            }
            let pane_opt = mouse_state.drag_pane.take();
            let anchor_opt = mouse_state.drag_anchor.take();
            if let (Some(pane), Some(anchor)) = (pane_opt, anchor_opt) {
                if let Some(tab_idx) = tab_index_for_pane(session_mgr, pane) {
                    if let Some(tab) = session_mgr.tabs.get_mut(tab_idx) {
                        let dragged = tab
                            .screen
                            .copy_mode
                            .as_ref()
                            .is_some_and(|cm| cm.cursor != anchor);
                        if dragged {
                            let text = tab.screen.selected_text();
                            tab.screen.exit_copy_mode();
                            if let Some(copied) = text.filter(|s| !s.is_empty()) {
                                return MouseAction::Copied(copied);
                            }
                        } else if tab.screen.copy_mode.is_some() {
                            tab.screen.exit_copy_mode();
                        }
                    }
                }
            }
            MouseAction::None
        }
        _ => MouseAction::None,
    }
}

/// Handle key events for the in-TUI interactive authentication / TOFU prompt modal.
pub fn handle_auth_prompt_key(
    key: KeyEvent,
    active_opt: &mut Option<ActiveAuthPrompt>,
    view: &mut AppView,
) {
    let Some(active) = active_opt.as_mut() else {
        *view = AppView::List;
        return;
    };

    match &active.modal.kind {
        AuthPromptKind::ConfirmHostKey { .. } => match key.code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                if let Some(taken) = active_opt.take() {
                    let _ = taken.reply.send(Ok(AuthPromptReply::Bool(true)));
                }
                *view = AppView::List;
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                if let Some(taken) = active_opt.take() {
                    let _ = taken.reply.send(Ok(AuthPromptReply::Bool(false)));
                }
                *view = AppView::List;
            }
            _ => {}
        },
        AuthPromptKind::Secret { .. } | AuthPromptKind::Text { .. } => {
            let is_secret = matches!(active.modal.kind, AuthPromptKind::Secret { .. });
            if is_secret
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('t' | 'T'))
            {
                active.modal.reveal_secret = !active.modal.reveal_secret;
                return;
            }
            match key.code {
                KeyCode::Enter => {
                    if let Some(taken) = active_opt.take() {
                        let val = taken.modal.input.as_str().to_string();
                        let _ = taken.reply.send(Ok(AuthPromptReply::Text(val)));
                    }
                    *view = AppView::List;
                }
                KeyCode::Esc => {
                    if let Some(taken) = active_opt.take() {
                        let _ = taken
                            .reply
                            .send(Err(AppError::Message("用户取消了认证输入".to_string())));
                    }
                    *view = AppView::List;
                }
                _ => {
                    active.modal.input.handle_edit_key(key);
                }
            }
        }
    }
}

/// 启动后台 SSH 连接任务：宽屏非原生模式创建非阻塞连接中标签页，其余模式显示可取消全屏覆盖层。
fn start_ssh_connect(
    cctx: &ConnectCtx<'_>,
    node: &Node,
    term_area: Rect,
    native_pty: bool,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    let want_tab = term_area.width >= 90 && !native_pty;
    let tab_id = want_tab.then(|| session_mgr.allocate_id());

    let node_clone = node.clone();
    let cfg_clone = cctx.cfg.clone();
    let known_hosts = cctx.known_hosts_path.to_path_buf();
    let home_clone = cctx.home.to_path_buf();
    let tx = cctx.conn_tx.clone();
    let prompter = TuiPrompter {
        tx: cctx.auth_tx.clone(),
    };

    let opts = crate::ssh::ConnectOptions::for_node(&node_clone);
    let join = cctx.rt.spawn(async move {
        let result = crate::ssh::establish_connection(
            &cfg_clone,
            &node_clone,
            &known_hosts,
            &home_clone,
            &prompter,
            opts,
        )
        .await;
        let _ = tx.send(ConnectResultMsg {
            tab_id,
            node: node_clone,
            native_pty,
            result,
        });
    });
    let abort_handle = join.abort_handle();

    if let Some(id) = tab_id {
        let ((cols, rows), _) = compute_terminal_pane_sizes(
            term_area,
            list_state.sidebar_visible,
            list_state.sidebar_width_pct,
            session_mgr.split_mode,
            session_mgr.tabs.len() + 1,
        );
        session_mgr.add_connecting_tab(id, node.clone(), cols, rows, abort_handle);
        *status_message = Some(format!(
            "正在后台连接 {} ({}:{})… 可切换其他标签页或按 ESC 取消",
            node.name, node.host, node.port
        ));
    } else {
        list_state.connecting = Some(ConnectingInfo {
            node: node.clone(),
            started_at: std::time::Instant::now(),
            native_pty,
            abort_handle: Some(abort_handle),
        });
        *status_message = Some(format!(
            "正在连接: {} ({}:{})…",
            node.name, node.host, node.port
        ));
    }
}

/// Reconnect an existing `SessionTab` in-place while preserving terminal scrollback.
fn reconnect_tab_by_id(
    cctx: &ConnectCtx<'_>,
    tab_id: usize,
    node: &Node,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    let node_clone = node.clone();
    let cfg_clone = cctx.cfg.clone();
    let known_hosts = cctx.known_hosts_path.to_path_buf();
    let home_clone = cctx.home.to_path_buf();
    let tx = cctx.conn_tx.clone();
    let prompter = TuiPrompter {
        tx: cctx.auth_tx.clone(),
    };
    let opts = crate::ssh::ConnectOptions::for_node(&node_clone);

    let join = cctx.rt.spawn(async move {
        let result = crate::ssh::establish_connection(
            &cfg_clone,
            &node_clone,
            &known_hosts,
            &home_clone,
            &prompter,
            opts,
        )
        .await;
        let _ = tx.send(ConnectResultMsg {
            tab_id: Some(tab_id),
            node: node_clone,
            native_pty: false,
            result,
        });
    });
    let abort_handle = join.abort_handle();
    if session_mgr.begin_reconnect_tab(tab_id, abort_handle) {
        *status_message = Some(format!(
            "正在重连 {} ({}:{})… (保留历史输出，按 ESC 取消)",
            node.name, node.host, node.port
        ));
    }
}

/// 在已建立连接的基础上无闪烁附加到已创建的标签页。
#[allow(clippy::too_many_arguments)]
fn attach_tab_from_established(
    rt: &tokio::runtime::Runtime,
    tab_id: usize,
    chain: ConnectedChain,
    node: &Node,
    size: (u16, u16),
    history_path: &std::path::Path,
    history: &mut Vec<HistoryEntry>,
    probe_mgr: &mut ProbeManager,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    let (cols, rows) = (size.0.max(10), size.1.max(4));
    let ts = current_unix_ts();
    let _ = record_connection(history_path, &node.name, &node.host, ts);
    *history = load_recent_connections(history_path, 10);

    let term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());
    let channel_res: Result<_, AppError> = rt.block_on(async {
        let ch = chain.target_handle.channel_open_session().await?;
        ch.request_pty(false, &term, cols as u32, rows as u32, 0, 0, &[])
            .await?;
        ch.request_shell(true).await?;
        Ok(ch)
    });

    let probe_key = (node.host.clone(), node.port);
    probe_mgr.invalidate(&probe_key);

    match channel_res {
        Ok(channel) => {
            let (cmd_tx, sftp_tx, tunnel_tx) = spawn_tab_channel_task(
                rt.handle(),
                tab_id,
                chain,
                channel,
                session_mgr.event_sender(),
            );
            if session_mgr.attach_established_tab(
                tab_id,
                cmd_tx,
                Some(sftp_tx),
                Some(tunnel_tx.clone()),
                (cols, rows),
            ) {
                let mut started_cnt = 0usize;
                let mut first_warn: Option<String> = None;
                for raw_rule in &node.forwards {
                    match parse_tunnel_rule(raw_rule) {
                        Ok(rule) => {
                            let (rtx, rrx) = tokio::sync::oneshot::channel();
                            if tunnel_tx
                                .send(TunnelReq::Start { rule, reply: rtx })
                                .is_ok()
                            {
                                match rt.block_on(rrx) {
                                    Ok(Ok(_)) => started_cnt += 1,
                                    Ok(Err(e)) => {
                                        if first_warn.is_none() {
                                            first_warn = Some(e.to_string());
                                        }
                                    }
                                    Err(_) => {}
                                }
                            }
                        }
                        Err(e) => {
                            if first_warn.is_none() {
                                first_warn = Some(e.to_string());
                            }
                        }
                    }
                }
                if let Some(warn) = first_warn {
                    *status_message = Some(format!(
                        "标签页已打开 (已启动 {started_cnt} 条隧道，部分失败: {warn})"
                    ));
                } else if started_cnt > 0 {
                    *status_message = Some(format!(
                        "已打开标签页: {} (自动启动 {started_cnt} 条隧道 · Alt+T 管理)",
                        node.name
                    ));
                } else {
                    *status_message = Some(format!(
                        "已打开标签页: {} (F2/Ctrl+B 切回侧边栏)",
                        node.name
                    ));
                }
            }
        }
        Err(err) => {
            session_mgr.mark_tab_error(tab_id, err.to_string());
            *status_message = Some(format!("打开会话通道失败: {err}"));
        }
    }
}

fn query_tab_tunnels(rt: &tokio::runtime::Runtime, tx: &TunnelReqTx) -> Vec<ActiveTunnelInfo> {
    let (rtx, rrx) = tokio::sync::oneshot::channel();
    if tx.send(TunnelReq::List { reply: rtx }).is_ok() {
        if let Ok(list) = rt.block_on(rrx) {
            return list;
        }
    }
    Vec::new()
}

pub fn open_tunnels_modal(
    rt: &tokio::runtime::Runtime,
    cfg: &ConfigFile,
    session_mgr: &SessionManager,
    tunnel_state: &mut Option<TunnelModalState>,
    view: &mut AppView,
    status_message: &mut Option<String>,
) {
    let Some(tab) = session_mgr.focused_tab() else {
        *status_message = Some("请先打开至少一个活跃 SSH 会话再管理隧道 (Alt+T)".to_string());
        return;
    };
    if tab.status != TabStatus::Active {
        *status_message = Some("当前会话尚未就绪或已断开，无法管理隧道".to_string());
        return;
    }
    let Some(tx) = tab.tunnel_req_tx.as_ref() else {
        *status_message = Some("当前标签页不支持隧道管理".to_string());
        return;
    };
    let active = query_tab_tunnels(rt, tx);
    let node_ref = cfg
        .nodes
        .iter()
        .enumerate()
        .find(|(_, n)| {
            n.name == tab.node.name && n.host == tab.node.host && n.port == tab.node.port
        })
        .map(|(i, n)| (i + 1, n));
    let (orig_id, node_obj) = match node_ref {
        Some((id, n)) => (Some(id), n),
        None => (None, &tab.node),
    };
    *tunnel_state = Some(TunnelModalState::from_session(
        tab.id,
        node_obj,
        orig_id,
        &active,
        &[],
    ));
    *view = AppView::Tunnels;
}

#[allow(clippy::too_many_arguments)]
pub fn handle_tunnels_key(
    key: KeyEvent,
    state: &mut TunnelModalState,
    view: &mut AppView,
    rt: &tokio::runtime::Runtime,
    resolved: &ResolvedConfig,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    let tab_opt = session_mgr.tabs.iter().find(|t| t.id == state.tab_id);
    let tx_opt = tab_opt.and_then(|t| t.tunnel_req_tx.clone());
    let tab_node = tab_opt.map(|t| t.node.clone());

    if let Some(mut input) = state.adding.take() {
        match key.code {
            KeyCode::Esc => {
                state.error = None;
            }
            KeyCode::Enter => {
                let raw = input.as_str().trim().to_string();
                match parse_tunnel_rule(&raw) {
                    Ok(rule) => {
                        state.error = None;
                        if let Some(tx) = tx_opt.as_ref() {
                            let (rtx, rrx) = tokio::sync::oneshot::channel();
                            if tx
                                .send(TunnelReq::Start {
                                    rule: rule.clone(),
                                    reply: rtx,
                                })
                                .is_ok()
                            {
                                match rt.block_on(rrx) {
                                    Ok(Ok(info)) => {
                                        *status_message = Some(format!(
                                            "已启动隧道: {} → {}",
                                            info.listen_display, info.target_display
                                        ));
                                    }
                                    Ok(Err(e)) => {
                                        state.error = Some(e.to_string());
                                        state.adding = Some(input);
                                        return;
                                    }
                                    Err(_) => {}
                                }
                            }
                            let active = query_tab_tunnels(rt, tx);
                            let node_obj = state
                                .original_node_id
                                .and_then(|id| cfg.nodes.get(id.saturating_sub(1)))
                                .or(tab_node.as_ref());
                            if let Some(n) = node_obj {
                                let prior = state.rows.clone();
                                *state = TunnelModalState::from_session(
                                    state.tab_id,
                                    n,
                                    state.original_node_id,
                                    &active,
                                    &prior,
                                );
                            }
                        } else {
                            let (_, listen_display, target_display) = rule.describe();
                            state.rows.push(TunnelRow {
                                raw_rule: rule.to_config_string(),
                                rule,
                                active_id: None,
                                listen_display,
                                target_display,
                                in_config: false,
                            });
                        }
                    }
                    Err(e) => {
                        state.error = Some(e.to_string());
                        state.adding = Some(input);
                    }
                }
            }
            _ => {
                input.handle_edit_key(key);
                state.adding = Some(input);
            }
        }
        return;
    }

    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
            *view = AppView::List;
        }
        KeyCode::Up | KeyCode::Char('k' | 'K') => {
            if state.cursor > 0 {
                state.cursor -= 1;
            }
        }
        KeyCode::Down | KeyCode::Char('j' | 'J') => {
            if state.cursor + 1 < state.rows.len() {
                state.cursor += 1;
            }
        }
        KeyCode::Char('a' | 'A') => {
            state.adding = Some(TextInput::default());
            state.error = None;
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            state.error = None;
            let Some(row) = state.rows.get(state.cursor).cloned() else {
                return;
            };
            let Some(tx) = tx_opt.as_ref() else {
                state.error = Some("当前会话已断开".to_string());
                return;
            };
            if let Some(active_id) = row.active_id {
                let (rtx, rrx) = tokio::sync::oneshot::channel();
                if tx
                    .send(TunnelReq::Stop {
                        id: active_id,
                        reply: rtx,
                    })
                    .is_ok()
                {
                    let _ = rt.block_on(rrx);
                }
                *status_message = Some(format!("已停止隧道: {}", row.listen_display));
            } else {
                let (rtx, rrx) = tokio::sync::oneshot::channel();
                if tx
                    .send(TunnelReq::Start {
                        rule: row.rule.clone(),
                        reply: rtx,
                    })
                    .is_ok()
                {
                    match rt.block_on(rrx) {
                        Ok(Ok(info)) => {
                            *status_message = Some(format!(
                                "已启动隧道: {} → {}",
                                info.listen_display, info.target_display
                            ));
                        }
                        Ok(Err(e)) => {
                            state.error = Some(e.to_string());
                            return;
                        }
                        Err(_) => {}
                    }
                }
            }
            let active = query_tab_tunnels(rt, tx);
            let node_obj = state
                .original_node_id
                .and_then(|id| cfg.nodes.get(id.saturating_sub(1)))
                .or(tab_node.as_ref());
            if let Some(n) = node_obj {
                let old_cursor = state.cursor;
                let mut rebuilt = TunnelModalState::from_session(
                    state.tab_id,
                    n,
                    state.original_node_id,
                    &active,
                    &state.rows,
                );
                rebuilt.cursor = old_cursor.min(rebuilt.rows.len().saturating_sub(1));
                *state = rebuilt;
            }
        }
        KeyCode::Char('s' | 'S') => {
            state.error = None;
            if resolved.read_only {
                state.error = Some("只读配置无法持久化隧道".to_string());
                return;
            }
            let Some(node_id) = state.original_node_id else {
                state.error = Some("当前节点未绑定到可写配置".to_string());
                return;
            };
            let Some(row) = state.rows.get_mut(state.cursor) else {
                return;
            };
            let Some(mut updated_node) = cfg.nodes.get(node_id.saturating_sub(1)).cloned() else {
                return;
            };
            if row.in_config {
                updated_node
                    .forwards
                    .retain(|raw| parse_tunnel_rule(raw).ok().as_ref() != Some(&row.rule));
            } else {
                updated_node.forwards.push(row.rule.to_config_string());
            }
            match replace_node_preserving_comments(raw_yaml, node_id, &updated_node) {
                Ok(next_yaml) => {
                    if let Err(e) = backup_config(&resolved.path)
                        .and_then(|_| fs::write(&resolved.path, &next_yaml).map_err(Into::into))
                    {
                        state.error = Some(format!("写入配置失败: {e}"));
                        return;
                    }
                    let _ = enforce_permissions_600(&resolved.path);
                    *raw_yaml = next_yaml;
                    if let Ok(parsed) = parse_config_str(raw_yaml) {
                        *cfg = parsed;
                    }
                    row.in_config = !row.in_config;
                    if let Some(tab) = session_mgr.tabs.iter_mut().find(|t| t.id == state.tab_id) {
                        tab.node.forwards = updated_node.forwards;
                    }
                    *status_message = Some(if row.in_config {
                        format!("已保存隧道到配置: {}", row.listen_display)
                    } else {
                        format!("已从配置移除隧道: {}", row.listen_display)
                    });
                }
                Err(e) => {
                    state.error = Some(format!("更新配置失败: {e}"));
                }
            }
        }
        KeyCode::Char('d' | 'D') => {
            state.error = None;
            if state.rows.is_empty() {
                return;
            }
            let row = state.rows.remove(state.cursor);
            if let (Some(active_id), Some(tx)) = (row.active_id, tx_opt.as_ref()) {
                let (rtx, rrx) = tokio::sync::oneshot::channel();
                if tx
                    .send(TunnelReq::Stop {
                        id: active_id,
                        reply: rtx,
                    })
                    .is_ok()
                {
                    let _ = rt.block_on(rrx);
                }
            }
            if row.in_config && !resolved.read_only {
                if let Some(node_id) = state.original_node_id {
                    if let Some(mut updated_node) =
                        cfg.nodes.get(node_id.saturating_sub(1)).cloned()
                    {
                        updated_node
                            .forwards
                            .retain(|raw| parse_tunnel_rule(raw).ok().as_ref() != Some(&row.rule));
                        if let Ok(next_yaml) =
                            replace_node_preserving_comments(raw_yaml, node_id, &updated_node)
                        {
                            if backup_config(&resolved.path).is_ok()
                                && fs::write(&resolved.path, &next_yaml).is_ok()
                            {
                                let _ = enforce_permissions_600(&resolved.path);
                                *raw_yaml = next_yaml;
                                if let Ok(parsed) = parse_config_str(raw_yaml) {
                                    *cfg = parsed;
                                }
                            }
                        }
                    }
                }
            }
            if !state.rows.is_empty() {
                state.cursor = state.cursor.min(state.rows.len() - 1);
            } else {
                state.cursor = 0;
            }
            *status_message = Some(format!("已删除隧道: {}", row.listen_display));
        }
        _ => {}
    }
}

fn open_sftp_workspace(
    cctx: &ConnectCtx<'_>,
    selected_node: Option<&Node>,
    session_mgr: &SessionManager,
    sftp_state: &mut Option<SftpModalState>,
    view: &mut AppView,
    status_message: &mut Option<String>,
) {
    let local_dir = std::env::current_dir().unwrap_or_else(|_| cctx.home.to_path_buf());
    let reusable: Option<(Node, SftpReqTx)> =
        if session_mgr.focus == WorkspaceFocus::Terminal && session_mgr.is_showing_terminal() {
            session_mgr.sftp_sender_for_focused()
        } else if let Some(node) = selected_node {
            session_mgr
                .sftp_sender_for_node(node)
                .map(|tx| (node.clone(), tx))
        } else {
            session_mgr.sftp_sender_for_focused()
        };

    if let Some((node, sftp_tx)) = reusable {
        *sftp_state = Some(spawn_sftp_worker_from_tab(
            cctx.rt, node, local_dir, sftp_tx,
        ));
        *view = AppView::Sftp;
        return;
    }

    if let Some(node) = selected_node {
        *sftp_state = Some(spawn_sftp_worker_connect(
            cctx.rt,
            cctx.cfg,
            node,
            cctx.known_hosts_path,
            cctx.home,
            cctx.auth_tx,
            local_dir,
        ));
        *view = AppView::Sftp;
    } else {
        *status_message = Some("请先打开会话标签页或选中具体节点".to_string());
    }
}

fn workspace_toggle_sidebar(
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    if session_mgr.has_tabs() {
        if session_mgr.focus == WorkspaceFocus::Sidebar {
            session_mgr.show_inspector = false;
            session_mgr.focus = WorkspaceFocus::Terminal;
        } else {
            list_state.sidebar_visible = true;
            session_mgr.focus = WorkspaceFocus::Sidebar;
        }
    } else {
        list_state.sidebar_visible = !list_state.sidebar_visible;
        *status_message = Some(if list_state.sidebar_visible {
            "已显示左侧会话树".to_string()
        } else {
            "已隐藏左侧会话树 (按 \\ 或 Ctrl+B 恢复)".to_string()
        });
    }
}

fn workspace_toggle_split(session_mgr: &mut SessionManager, status_message: &mut Option<String>) {
    match session_mgr.cycle_split_mode() {
        Ok(mode) => {
            *status_message = Some(format!("视图布局: {}", mode.label()));
        }
        Err(msg) => {
            *status_message = Some(msg.to_string());
        }
    }
}

fn workspace_swap_panes(session_mgr: &mut SessionManager, status_message: &mut Option<String>) {
    match session_mgr.swap_split_panes() {
        Ok(()) => {
            *status_message = Some("已互换分屏窗格".to_string());
        }
        Err(msg) => {
            *status_message = Some(msg.to_string());
        }
    }
}

fn sidebar_width_file_for_config(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".sidebar_width")
}

/// Load persisted sidebar width percentage (clamped `15..=65`), falling back to `34`.
pub fn load_sidebar_width_pct(config_path: &Path) -> u16 {
    let path = sidebar_width_file_for_config(config_path);
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(pct) = raw.trim().parse::<u16>() {
            return pct.clamp(SIDEBAR_WIDTH_MIN_PCT, SIDEBAR_WIDTH_MAX_PCT);
        }
    }
    SIDEBAR_WIDTH_DEFAULT_PCT
}

/// Persist sidebar width percentage next to the configuration file.
pub fn save_sidebar_width_pct(config_path: &Path, pct: u16) -> Result<(), AppError> {
    let path = sidebar_width_file_for_config(config_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let clamped = pct.clamp(SIDEBAR_WIDTH_MIN_PCT, SIDEBAR_WIDTH_MAX_PCT);
    fs::write(path, format!("{clamped}\n"))?;
    Ok(())
}

/// Suspend TUI, invoke `$VISUAL`/`$EDITOR`/`vi` on a downloaded temp file, then upload if modified.
fn run_remote_editor_for_sftp(
    screen: &mut TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    pending: PendingRemoteEdit,
    sftp: &mut SftpModalState,
    status_message: &mut Option<String>,
) -> Result<(), AppError> {
    let editor_spec = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".to_string());
    let mut parts = editor_spec.split_whitespace();
    let bin = parts.next().unwrap_or("vi");
    let extra_args: Vec<&str> = parts.collect();

    screen.suspend();
    let cmd_res = std::process::Command::new(bin)
        .args(extra_args)
        .arg(&pending.local_temp_path)
        .status();
    screen.resume()?;
    terminal.clear()?;

    match cmd_res {
        Ok(st) if st.success() => match fs::read(&pending.local_temp_path) {
            Ok(updated) if updated != pending.original_bytes => {
                let remote_path = pending.remote_path.clone();
                sftp.send_cmd(SftpWorkerCmd::UploadEdited {
                    local_temp_path: pending.local_temp_path,
                    remote_path: remote_path.clone(),
                });
                let msg = format!("检测到修改，正在回传: {remote_path}");
                sftp.status_line = Some(msg.clone());
                *status_message = Some(msg);
            }
            Ok(_) => {
                let _ = fs::remove_file(&pending.local_temp_path);
                let msg = "文件未修改，已取消回传".to_string();
                sftp.status_line = Some(msg.clone());
                *status_message = Some(msg);
            }
            Err(e) => {
                let _ = fs::remove_file(&pending.local_temp_path);
                let msg = format!("读取编辑后文件失败: {e}");
                sftp.status_line = Some(msg.clone());
                *status_message = Some(msg);
            }
        },
        Ok(st) => {
            let _ = fs::remove_file(&pending.local_temp_path);
            let msg = format!("编辑器退出异常 ({st})，已放弃回传");
            sftp.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
        Err(e) => {
            let _ = fs::remove_file(&pending.local_temp_path);
            let msg = format!("无法启动编辑器 '{bin}': {e}");
            sftp.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
    }
    Ok(())
}

fn workspace_resize_sidebar(
    list_state: &mut ListUiState,
    delta: i16,
    status_message: &mut Option<String>,
) {
    let next = (i16::try_from(list_state.sidebar_width_pct)
        .unwrap_or(SIDEBAR_WIDTH_DEFAULT_PCT as i16)
        + delta)
        .clamp(SIDEBAR_WIDTH_MIN_PCT as i16, SIDEBAR_WIDTH_MAX_PCT as i16);
    list_state.sidebar_width_pct = next as u16;
    *status_message = Some(format!("左侧会话树宽度: {}%", list_state.sidebar_width_pct));
}

fn workspace_toggle_compose(session_mgr: &mut SessionManager, status_message: &mut Option<String>) {
    if !session_mgr.has_tabs() {
        *status_message = Some("请先打开至少一个会话标签页".to_string());
    } else if session_mgr.focus == WorkspaceFocus::ComposeBar {
        session_mgr.focus = if session_mgr.is_showing_terminal() {
            WorkspaceFocus::Terminal
        } else {
            WorkspaceFocus::Sidebar
        };
    } else {
        session_mgr.focus = WorkspaceFocus::ComposeBar;
    }
}

fn workspace_toggle_mouse(list_state: &mut ListUiState, status_message: &mut Option<String>) {
    list_state.mouse_enabled = !list_state.mouse_enabled;
    *status_message = Some(if list_state.mouse_enabled {
        "已开启终端鼠标支持（滚轮/点击/拖选复制）".to_string()
    } else {
        "已暂停终端鼠标捕获（方便使用终端原生划词复制，按 Alt+M 恢复）".to_string()
    });
}

/// Handle key navigation, filtering, and action selection inside the Command Palette modal.
pub fn handle_command_palette_key(
    key: KeyEvent,
    state: &mut CommandPaletteState,
    view: &mut AppView,
) -> Option<PaletteAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let filtered = state.filtered_indices();
    let move_up = key.code == KeyCode::Up || (ctrl && matches!(key.code, KeyCode::Char('p' | 'P')));
    let move_down =
        key.code == KeyCode::Down || (ctrl && matches!(key.code, KeyCode::Char('n' | 'N')));

    if key.code == KeyCode::Esc {
        *view = AppView::List;
        return None;
    }
    if move_up {
        if !filtered.is_empty() {
            state.cursor = if state.cursor == 0 {
                filtered.len() - 1
            } else {
                state.cursor - 1
            };
        }
        return None;
    }
    if move_down {
        if !filtered.is_empty() {
            state.cursor = (state.cursor + 1) % filtered.len();
        }
        return None;
    }
    if key.code == KeyCode::Enter {
        let selected = filtered
            .get(state.cursor.min(filtered.len().saturating_sub(1)))
            .copied()
            .map(|idx| state.items[idx].action);
        *view = AppView::List;
        return selected;
    }
    if state.input.handle_edit_key(key) {
        state.cursor = 0;
    }
    None
}

pub fn handle_workspace_global_key(
    key: KeyEvent,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if key.code == KeyCode::F(2) || (ctrl && matches!(key.code, KeyCode::Char('b' | 'B'))) {
        workspace_toggle_sidebar(list_state, session_mgr, status_message);
        return true;
    }

    if key.code == KeyCode::F(3) || (ctrl && key.code == KeyCode::Char('\\')) {
        workspace_toggle_split(session_mgr, status_message);
        return true;
    }

    if key.code == KeyCode::F(6) || (alt && matches!(key.code, KeyCode::Char('b' | 'B'))) {
        workspace_toggle_compose(session_mgr, status_message);
        return true;
    }

    if ctrl && matches!(key.code, KeyCode::Char('w' | 'W')) && session_mgr.has_tabs() {
        if let Some(closed) = session_mgr.close_focused_tab() {
            *status_message = Some(format!("已关闭标签页: {closed}"));
        }
        return true;
    }

    if alt && matches!(key.code, KeyCode::Char('m' | 'M')) {
        workspace_toggle_mouse(list_state, status_message);
        return true;
    }

    if alt {
        match key.code {
            KeyCode::Char('[' | '-' | ',') => {
                workspace_resize_sidebar(list_state, -3, status_message);
                return true;
            }
            KeyCode::Char(']' | '=' | '+' | '.') => {
                workspace_resize_sidebar(list_state, 3, status_message);
                return true;
            }
            KeyCode::Char('x' | 'X') => {
                workspace_swap_panes(session_mgr, status_message);
                return true;
            }
            KeyCode::Left => {
                if session_mgr.has_tabs() {
                    session_mgr.cycle_tab(false);
                }
                return true;
            }
            KeyCode::Right => {
                if session_mgr.has_tabs() {
                    session_mgr.cycle_tab(true);
                }
                return true;
            }
            KeyCode::Char('0') => {
                if session_mgr.has_tabs() {
                    session_mgr.show_inspector = !session_mgr.show_inspector;
                    if session_mgr.show_inspector {
                        session_mgr.focus = WorkspaceFocus::Sidebar;
                    } else {
                        session_mgr.focus = WorkspaceFocus::Terminal;
                    }
                }
                return true;
            }
            KeyCode::Char(c @ '1'..='9') => {
                let idx = (c as usize) - ('1' as usize);
                if idx < session_mgr.tabs.len() {
                    session_mgr.select_tab(idx);
                }
                return true;
            }
            KeyCode::Char('p' | 'P') => {
                session_mgr.toggle_split_pane_focus();
                return true;
            }
            _ => {}
        }
    }

    false
}

/// 在已建立连接的基础上全屏运行交互式会话（窄屏）。
#[allow(clippy::too_many_arguments)]
fn launch_ssh_from_established(
    rt: &tokio::runtime::Runtime,
    screen: &mut TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    chain: ConnectedChain,
    node: &crate::config::model::Node,
    status_message: &mut Option<String>,
) -> Result<(), AppError> {
    screen.suspend();

    let channel = rt.block_on(chain.target_handle.channel_open_session())?;
    let code = rt.block_on(crate::ssh::pty::run_interactive_session(
        channel,
        crate::ssh::SessionIo::Stdio,
    ));

    screen.resume()?;
    terminal.clear()?;

    match code {
        Ok(0) => {
            *status_message = Some(format!("会话已结束: {} ({})", node.name, node.host));
        }
        Ok(c) => {
            *status_message = Some(format!("会话退出码: {c}"));
        }
        Err(err) => {
            *status_message = Some(format!("会话异常 (退出码 {}): {err}", err.exit_code()));
        }
    }
    Ok(())
}

/// Collect sorted, deduplicated candidate values for `FormField::Group`, `Jump`, and `Keypath`.
pub fn collect_form_candidates(
    cfg: &ConfigFile,
    home: &std::path::Path,
    field: FormField,
) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    match field {
        FormField::Group => {
            for n in &cfg.nodes {
                let g = n.group.trim();
                if !g.is_empty() {
                    set.insert(g.to_string());
                }
            }
        }
        FormField::Jump => {
            for n in &cfg.nodes {
                let name = n.name.trim();
                if !name.is_empty() {
                    set.insert(name.to_string());
                }
            }
        }
        FormField::Keypath => {
            for n in &cfg.nodes {
                let kp = n.keypath.trim();
                if !kp.is_empty() {
                    set.insert(kp.to_string());
                }
            }
            let ssh_dir = home.join(".ssh");
            if let Ok(entries) = fs::read_dir(ssh_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if fname.ends_with(".pub")
                        || fname.starts_with("known_hosts")
                        || fname.starts_with("config")
                        || fname == "authorized_keys"
                        || fname.starts_with('.')
                    {
                        continue;
                    }
                    set.insert(format!("~/.ssh/{fname}"));
                }
            }
        }
        _ => {}
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}

/// Handle editing/navigation keys (streaming input, `Ctrl+T` password reveal, candidate cycling) on `NodeFormState`.
pub fn handle_form_input_key(
    key: KeyEvent,
    form: &mut NodeFormState,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl && matches!(key.code, KeyCode::Char('t' | 'T')) {
        form.reveal_pass = !form.reveal_pass;
        return true;
    }

    if form.editing {
        match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                form.editing = false;
            }
            KeyCode::Up | KeyCode::BackTab => {
                form.editing = false;
                form.focused = if form.focused == 0 {
                    FormField::ALL.len() - 1
                } else {
                    form.focused - 1
                };
            }
            KeyCode::Down | KeyCode::Tab => {
                form.editing = false;
                form.focused = (form.focused + 1) % FormField::ALL.len();
            }
            _ => {
                let idx = form.focused;
                let mut cursor = form.cursor;
                if edit_string_with_cursor(&mut form.values[idx], &mut cursor, key) {
                    form.cursor = cursor;
                }
            }
        }
        return true;
    }

    match key.code {
        KeyCode::Up | KeyCode::BackTab => {
            form.focused = if form.focused == 0 {
                FormField::ALL.len() - 1
            } else {
                form.focused - 1
            };
            true
        }
        KeyCode::Down | KeyCode::Tab => {
            form.focused = (form.focused + 1) % FormField::ALL.len();
            true
        }
        KeyCode::Left => {
            if !form.cycle_active_choice(false) {
                let candidates = collect_form_candidates(cfg, home, form.active_field());
                form.cycle_field_candidate(&candidates, false);
            }
            true
        }
        KeyCode::Right => {
            if !form.cycle_active_choice(true) {
                let candidates = collect_form_candidates(cfg, home, form.active_field());
                form.cycle_field_candidate(&candidates, true);
            }
            true
        }
        KeyCode::Char(' ') if form.active_field().is_choice() => {
            form.cycle_active_choice(true);
            true
        }
        KeyCode::Enter if form.active_field().is_choice() => {
            form.cycle_active_choice(true);
            true
        }
        KeyCode::Enter => {
            form.begin_edit();
            true
        }
        KeyCode::Char(c) if !ctrl && !alt && !form.active_field().is_choice() => {
            form.begin_edit();
            let idx = form.focused;
            let mut cursor = form.cursor;
            if edit_string_with_cursor(
                &mut form.values[idx],
                &mut cursor,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            ) {
                form.cursor = cursor;
            }
            true
        }
        KeyCode::Backspace if !form.active_field().is_choice() => {
            form.begin_edit();
            let idx = form.focused;
            let mut cursor = form.cursor;
            if edit_string_with_cursor(&mut form.values[idx], &mut cursor, key) {
                form.cursor = cursor;
            }
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_form_key(
    key: KeyEvent,
    form_opt: &mut Option<NodeFormState>,
    view: &mut AppView,
    resolved: &ResolvedConfig,
    home: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    probe_mgr: &mut ProbeManager,
    mutation_state: &mut TuiMutationState,
    pending_select_id: &mut Option<usize>,
    status_message: &mut Option<String>,
) {
    let Some(form) = form_opt.as_mut() else {
        *view = AppView::List;
        return;
    };

    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('s' | 'S'))
    {
        match form.to_node() {
            Ok(node) => {
                let saved_id = form.edit_id.unwrap_or(cfg.nodes.len() + 1);
                let candidate_yaml = if let Some(id) = form.edit_id {
                    match replace_node_preserving_comments(raw_yaml, id, &node) {
                        Ok(y) => y,
                        Err(e) => {
                            form.error = Some(e.to_string());
                            return;
                        }
                    }
                } else {
                    append_node_preserving_comments(raw_yaml, &node)
                };

                let candidate_cfg = match parse_config_str(&candidate_yaml)
                    .and_then(|c| validate_config(&c).map(|_| c))
                {
                    Ok(c) => c,
                    Err(e) => {
                        form.error = Some(e.to_string());
                        return;
                    }
                };

                if let Err(e) = backup_config(&resolved.path)
                    .and_then(|_| fs::write(&resolved.path, &candidate_yaml).map_err(Into::into))
                {
                    form.error = Some(e.to_string());
                    return;
                }
                let _ = enforce_permissions_600(&resolved.path);
                mutation_state.invalidate_undo();
                let dup_count = candidate_cfg
                    .nodes
                    .iter()
                    .filter(|n| n.name == node.name)
                    .count();
                *raw_yaml = candidate_yaml;
                *cfg = candidate_cfg;
                probe_mgr.clear();
                *pending_select_id = Some(saved_id);
                *status_message = Some(if dup_count > 1 {
                    format!("已保存节点: {} (提示: 存在同名节点)", node.name)
                } else {
                    format!("已保存节点: {}", node.name)
                });
                *form_opt = None;
                *view = AppView::List;
            }
            Err(e) => {
                form.error = Some(e.to_string());
            }
        }
        return;
    }

    if !handle_form_input_key(key, form, cfg, home) && key.code == KeyCode::Esc {
        *form_opt = None;
        *view = AppView::List;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalCopyAction {
    None,
    Copied(String),
    SaveLog,
    Exited,
}

/// Export a terminal's scrollback and viewport contents to a timestamped log file inside `dir`.
pub fn save_terminal_log_in_dir(
    screen: &TermScreen,
    node_name: &str,
    dir: &std::path::Path,
    ts: i64,
) -> Result<PathBuf, AppError> {
    fs::create_dir_all(dir)?;
    let safe_name: String = node_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base = if safe_name.is_empty() {
        "session"
    } else {
        safe_name.as_str()
    };
    let path = dir.join(format!("session-{base}-{ts}.log"));
    let mut text = screen.dump_all_text();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    fs::write(&path, text)?;
    let _ = enforce_permissions_600(&path);
    Ok(path)
}

fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    let osc52 = encode_osc52_copy(text);
    let mut stdout = io::stdout();
    let _ = stdout.write_all(osc52.as_bytes());
    let _ = stdout.flush();

    for (cmd, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
        ("pbcopy", &[][..]),
    ] {
        if let Ok(mut child) = std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
            break;
        }
    }
}

/// Handle copy/search mode and scrollback keys for the embedded terminal pane.
/// Returns `Some(action)` when the key was handled internally (not sent to remote PTY).
pub fn handle_terminal_copy_or_scroll_key(
    screen: &mut TermScreen,
    key: KeyEvent,
) -> Option<TerminalCopyAction> {
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    if screen.copy_mode.is_none() {
        if key.code == KeyCode::F(10) {
            return Some(TerminalCopyAction::SaveLog);
        }
        if key.code == KeyCode::F(7) || (alt && key.code == KeyCode::Char('/')) {
            screen.enter_copy_mode(true);
            return Some(TerminalCopyAction::None);
        }
        if key.code == KeyCode::F(8) || (alt && matches!(key.code, KeyCode::Char('v' | 'V'))) {
            screen.enter_copy_mode(false);
            return Some(TerminalCopyAction::None);
        }
        if (shift && key.code == KeyCode::PageUp) || (alt && key.code == KeyCode::Up) {
            screen.scroll_up_view(5);
            return Some(TerminalCopyAction::None);
        }
        if (shift && key.code == KeyCode::PageDown) || (alt && key.code == KeyCode::Down) {
            screen.scroll_down_view(5);
            return Some(TerminalCopyAction::None);
        }
        return None;
    }

    let typing_search = screen.copy_mode.as_ref().is_some_and(|c| c.search_typing);
    if typing_search {
        match key.code {
            KeyCode::Esc => {
                let keep_open = screen
                    .copy_mode
                    .as_ref()
                    .is_some_and(|c| !c.search_query.is_empty() || c.anchor.is_some());
                if keep_open {
                    if let Some(ref mut cm) = screen.copy_mode {
                        cm.search_typing = false;
                    }
                    return Some(TerminalCopyAction::None);
                }
                screen.exit_copy_mode();
                return Some(TerminalCopyAction::Exited);
            }
            KeyCode::Enter => {
                if let Some(ref mut cm) = screen.copy_mode {
                    cm.search_typing = false;
                }
            }
            KeyCode::Backspace => {
                let mut q = screen
                    .copy_mode
                    .as_ref()
                    .map(|c| c.search_query.clone())
                    .unwrap_or_default();
                q.pop();
                screen.update_copy_search(q);
            }
            KeyCode::Up => {
                screen.jump_copy_match(false);
            }
            KeyCode::Down => {
                screen.jump_copy_match(true);
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                let mut q = screen
                    .copy_mode
                    .as_ref()
                    .map(|cm| cm.search_query.clone())
                    .unwrap_or_default();
                q.push(c);
                screen.update_copy_search(q);
            }
            _ => {}
        }
        return Some(TerminalCopyAction::None);
    }

    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            screen.exit_copy_mode();
            return Some(TerminalCopyAction::Exited);
        }
        KeyCode::Char('/') | KeyCode::F(7) => {
            if let Some(ref mut cm) = screen.copy_mode {
                cm.search_typing = true;
            }
        }
        KeyCode::Char(' ') | KeyCode::Char('v') => {
            screen.toggle_copy_selection();
        }
        KeyCode::Char('y') | KeyCode::Enter => {
            let copied = screen
                .selected_text()
                .or_else(|| screen.copy_current_line_text());
            screen.exit_copy_mode();
            if let Some(text) = copied {
                return Some(TerminalCopyAction::Copied(text));
            }
            return Some(TerminalCopyAction::Exited);
        }
        KeyCode::Char('w') | KeyCode::F(10) => {
            return Some(TerminalCopyAction::SaveLog);
        }
        KeyCode::Char('n') => {
            screen.jump_copy_match(true);
        }
        KeyCode::Char('N') => {
            screen.jump_copy_match(false);
        }
        KeyCode::Up | KeyCode::Char('k') => screen.move_copy_cursor(-1, 0),
        KeyCode::Down | KeyCode::Char('j') => screen.move_copy_cursor(1, 0),
        KeyCode::Left | KeyCode::Char('h') => screen.move_copy_cursor(0, -1),
        KeyCode::Right | KeyCode::Char('l') => screen.move_copy_cursor(0, 1),
        KeyCode::PageUp => {
            let step = (screen.size().1 as isize / 2).max(1);
            screen.move_copy_cursor(-step, 0);
        }
        KeyCode::PageDown => {
            let step = (screen.size().1 as isize / 2).max(1);
            screen.move_copy_cursor(step, 0);
        }
        KeyCode::Char('u') if ctrl => {
            let step = (screen.size().1 as isize / 2).max(1);
            screen.move_copy_cursor(-step, 0);
        }
        KeyCode::Char('d') if ctrl => {
            let step = (screen.size().1 as isize / 2).max(1);
            screen.move_copy_cursor(step, 0);
        }
        KeyCode::Home | KeyCode::Char('0') | KeyCode::Char('^') => {
            if let Some(row) = screen.copy_mode.as_ref().map(|c| c.cursor.abs_row) {
                screen.set_copy_cursor_pos(row, 0);
            }
        }
        KeyCode::End | KeyCode::Char('$') => {
            screen.copy_cursor_to_line_end();
        }
        KeyCode::Char('g') => screen.set_copy_cursor_pos(0, 0),
        KeyCode::Char('G') => {
            let last = screen.total_lines().saturating_sub(1);
            screen.set_copy_cursor_pos(last, 0);
        }
        _ => {}
    }

    Some(TerminalCopyAction::None)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SnippetsFile {
    #[serde(default)]
    snippets: Vec<CommandSnippet>,
}

fn save_custom_snippets(state: &SnippetsState) -> Result<(), AppError> {
    if !state.config_dir.as_os_str().is_empty() {
        fs::create_dir_all(&state.config_dir)?;
    }
    let custom: Vec<CommandSnippet> = state.items.iter().filter(|s| !s.builtin).cloned().collect();
    let yaml = serde_yaml::to_string(&SnippetsFile { snippets: custom })
        .map_err(|e| AppError::Message(e.to_string()))?;
    let path = state.config_dir.join("snippets.yaml");
    fs::write(&path, yaml)?;
    let _ = enforce_permissions_600(&path);
    Ok(())
}

/// Load custom snippets from `<config_dir>/snippets.yaml` combined with built-in defaults.
pub fn load_snippets_for_config(config_path: &std::path::Path) -> SnippetsState {
    let config_dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let mut items = Vec::new();
    let snippets_path = config_dir.join("snippets.yaml");
    if let Ok(raw) = fs::read_to_string(&snippets_path) {
        if let Ok(parsed) = serde_yaml::from_str::<SnippetsFile>(&raw) {
            for mut s in parsed.snippets {
                s.builtin = false;
                items.push(s);
            }
        }
    }

    let defaults = [
        ("系统负载与内存", "uptime && free -h"),
        ("磁盘空间统计", "df -hT"),
        ("监听端口排查", "ss -tulpn"),
        ("近期系统日志", "journalctl -n 50 --no-pager"),
        ("异常服务检查", "systemctl --failed"),
        (
            "运行中容器",
            "docker ps --format \"table {{.Names}}\\t{{.Status}}\\t{{.Ports}}\"",
        ),
    ];
    for (title, command) in defaults {
        if !items.iter().any(|s| s.command == command) {
            items.push(CommandSnippet {
                title: title.to_string(),
                command: command.to_string(),
                builtin: true,
            });
        }
    }

    SnippetsState {
        items,
        cursor: 0,
        adding: None,
        filter: TextInput::default(),
        searching: false,
        config_dir,
    }
}

/// Handle key navigation, filtering, and actions inside the Snippets popup modal.
pub fn handle_snippets_key(
    key: KeyEvent,
    state: &mut SnippetsState,
    view: &mut AppView,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    if let Some(ref mut draft) = state.adding {
        match key.code {
            KeyCode::Esc => {
                state.adding = None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                draft.editing_command = !draft.editing_command;
            }
            KeyCode::Enter => {
                if !draft.editing_command {
                    if !draft.title.as_str().trim().is_empty() {
                        draft.editing_command = true;
                    }
                } else {
                    let title = draft.title.as_str().trim().to_string();
                    let command = draft.command.as_str().trim().to_string();
                    if title.is_empty() || command.is_empty() {
                        *status_message = Some("片段名称和命令不能为空".to_string());
                    } else {
                        state.items.insert(
                            0,
                            CommandSnippet {
                                title: title.clone(),
                                command,
                                builtin: false,
                            },
                        );
                        state.cursor = 0;
                        state.filter.clear();
                        state.searching = false;
                        state.adding = None;
                        match save_custom_snippets(state) {
                            Ok(()) => {
                                *status_message = Some(format!("已保存自定义片段: {title}"));
                            }
                            Err(e) => {
                                *status_message = Some(format!("保存片段失败: {e}"));
                            }
                        }
                    }
                }
            }
            _ => {
                if draft.editing_command {
                    draft.command.handle_edit_key(key);
                } else {
                    draft.title.handle_edit_key(key);
                }
            }
        }
        return;
    }

    if state.searching {
        let filtered_len = state.filtered_indices().len();
        match key.code {
            KeyCode::Esc => {
                if !state.filter.is_empty() {
                    state.filter.clear();
                    state.cursor = 0;
                } else {
                    state.searching = false;
                }
            }
            KeyCode::Enter => {
                state.searching = false;
            }
            KeyCode::Up if filtered_len > 0 => {
                state.cursor = if state.cursor == 0 {
                    filtered_len - 1
                } else {
                    state.cursor - 1
                };
            }
            KeyCode::Down if filtered_len > 0 => {
                state.cursor = (state.cursor + 1) % filtered_len;
            }
            _ => {
                if state.filter.handle_edit_key(key) {
                    state.cursor = 0;
                }
            }
        }
        return;
    }

    let filtered = state.filtered_indices();
    let len = filtered.len();
    let real_idx = (!filtered.is_empty()).then(|| filtered[state.cursor.min(len - 1)]);

    match key.code {
        KeyCode::Esc => {
            if !state.filter.is_empty() {
                state.filter.clear();
                state.cursor = 0;
            } else {
                *view = AppView::List;
            }
        }
        KeyCode::Char('q' | 'Q') => {
            *view = AppView::List;
        }
        KeyCode::Char('/') => {
            state.searching = true;
        }
        KeyCode::Up | KeyCode::Char('k') if len > 0 => {
            state.cursor = if state.cursor == 0 {
                len - 1
            } else {
                state.cursor - 1
            };
        }
        KeyCode::Down | KeyCode::Char('j') if len > 0 => {
            state.cursor = (state.cursor + 1) % len;
        }
        KeyCode::Char('a' | 'A') => {
            state.adding = Some(SnippetAddDraft::default());
        }
        KeyCode::Char('d' | 'D') => {
            if let Some(idx) = real_idx {
                if let Some(snip) = state.items.get(idx) {
                    if snip.builtin {
                        *status_message = Some("内置默认片段不可删除".to_string());
                    } else {
                        let removed = state.items.remove(idx);
                        let new_len = state.filtered_indices().len();
                        if new_len > 0 {
                            state.cursor = state.cursor.min(new_len - 1);
                        } else {
                            state.cursor = 0;
                        }
                        match save_custom_snippets(state) {
                            Ok(()) => {
                                *status_message = Some(format!("已删除片段: {}", removed.title));
                            }
                            Err(e) => {
                                *status_message = Some(format!("删除同步失败: {e}"));
                            }
                        }
                    }
                }
            }
        }
        KeyCode::Enter => {
            if let Some(snip) = real_idx.and_then(|idx| state.items.get(idx)) {
                if session_mgr.has_tabs() {
                    let payload = format!("{}\n", snip.command);
                    session_mgr.send_bytes_to_focused(payload.as_bytes());
                    session_mgr.show_inspector = false;
                    session_mgr.focus = WorkspaceFocus::Terminal;
                    *status_message = Some(format!("已发送片段: {}", snip.title));
                } else {
                    *status_message = Some("请先打开至少一个会话标签页".to_string());
                }
            }
            *view = AppView::List;
        }
        KeyCode::Char('b' | 'B') => {
            if let Some(snip) = real_idx.and_then(|idx| state.items.get(idx)) {
                let sent = session_mgr.broadcast_command(&snip.command);
                *status_message = Some(format!(
                    "已广播片段 '{}' 到 {} 个活跃会话",
                    snip.title, sent
                ));
            }
            *view = AppView::List;
        }
        KeyCode::Tab | KeyCode::Char('e' | 'E') => {
            if let Some(snip) = real_idx.and_then(|idx| state.items.get(idx)) {
                session_mgr.compose_input = TextInput::new(&snip.command);
                session_mgr.focus = WorkspaceFocus::ComposeBar;
                *status_message = Some(format!("已填入广播栏: {}", snip.title));
            }
            *view = AppView::List;
        }
        _ => {}
    }
}

/// Build the initial export menu modal state.
pub fn open_export_prompt() -> IoPromptState {
    IoPromptState {
        title: "导出配置".to_string(),
        prompt: "选择导出方式:\n  1) Base64 完整（含明文凭据）\n  2) Base64 脱敏（掩码明文密码）\n  3) 保存 YAML 文件\n  4) 导出 SSH Config 文件"
            .to_string(),
        input: String::new(),
        input_cursor: 0,
        output_preview: None,
        mode: IoInputMode::ChooseExport,
    }
}

/// Handle key input while an export modal (`ChooseExport`, `ExportFilePath`,
/// `ExportSshConfigPath`, or `ShowBase64`) is active.
pub fn handle_export_io_key(
    key: KeyEvent,
    io_opt: &mut Option<IoPromptState>,
    view: &mut AppView,
    home: &std::path::Path,
    raw_yaml: &str,
    cfg: &ConfigFile,
    status_message: &mut Option<String>,
) {
    let Some(io_state) = io_opt.as_mut() else {
        *view = AppView::List;
        return;
    };

    if io_state.output_preview.is_some() {
        *io_opt = None;
        *view = AppView::List;
        return;
    }

    match io_state.mode {
        IoInputMode::ChooseExport => match key.code {
            KeyCode::Char('1') => {
                io_state.mode = IoInputMode::ShowBase64;
                io_state.prompt = "Base64 导出内容（包含明文凭据，请妥善保管）:".to_string();
                io_state.output_preview = Some(encode_config_base64(raw_yaml));
            }
            KeyCode::Char('2') => {
                io_state.mode = IoInputMode::ShowBase64;
                io_state.prompt = "Base64 脱敏导出内容（已掩码明文密码）:".to_string();
                let redacted = redact_config_passwords_str(cfg);
                io_state.output_preview = Some(encode_config_base64(&redacted));
            }
            KeyCode::Char('3') => {
                io_state.mode = IoInputMode::ExportFilePath;
                io_state.prompt =
                    "请输入 YAML 导出路径 (留空默认 ./ssh-manager-config.yaml):".to_string();
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Char('4') => {
                io_state.mode = IoInputMode::ExportSshConfigPath;
                io_state.prompt = "请输入 SSH Config 导出路径 (留空默认 ./ssh_config):".to_string();
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {}
        },
        IoInputMode::ExportFilePath | IoInputMode::ExportSshConfigPath => match key.code {
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            KeyCode::Enter => {
                let is_ssh_cfg = io_state.mode == IoInputMode::ExportSshConfigPath;
                let default_path = if is_ssh_cfg {
                    "./ssh_config"
                } else {
                    "./ssh-manager-config.yaml"
                };
                let raw_target = if io_state.input.trim().is_empty() {
                    default_path
                } else {
                    io_state.input.trim()
                };
                let target_path = expand_tilde(raw_target, home);
                let content = if is_ssh_cfg {
                    export_ssh_config_str(cfg)
                } else {
                    raw_yaml.to_string()
                };
                match fs::write(&target_path, content) {
                    Ok(_) => {
                        let _ = enforce_permissions_600(&target_path);
                        *status_message = Some(format!("已导出到: {}", target_path.display()));
                    }
                    Err(e) => {
                        *status_message = Some(format!("导出失败: {e}"));
                    }
                }
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {
                edit_string_with_cursor(&mut io_state.input, &mut io_state.input_cursor, key);
            }
        },
        _ => {}
    }
}

/// Build the initial import menu modal state.
pub fn open_import_prompt() -> IoPromptState {
    IoPromptState {
        title: "导入配置".to_string(),
        prompt: "选择导入方式:\n  1) Base64 字符串（覆盖当前配置）\n  2) YAML 配置文件（覆盖当前配置）\n  3) OpenSSH Config 追加导入（默认 ~/.ssh/config）"
            .to_string(),
        input: String::new(),
        input_cursor: 0,
        output_preview: None,
        mode: IoInputMode::ChooseImport,
    }
}

fn persist_imported_yaml(
    yaml: String,
    new_cfg: ConfigFile,
    config_path: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    success_msg: String,
    status_message: &mut Option<String>,
) -> bool {
    let _ = backup_config(config_path);
    match fs::write(config_path, &yaml) {
        Ok(()) => {
            let _ = enforce_permissions_600(config_path);
            *raw_yaml = yaml;
            *cfg = new_cfg;
            *status_message = Some(success_msg);
            true
        }
        Err(e) => {
            *status_message = Some(format!("导入写入失败: {e}"));
            false
        }
    }
}

/// Import YAML or OpenSSH entries into `raw_yaml` / `cfg` and persist to `config_path`.
pub fn apply_ssh_config_import_from_path(
    src: &std::path::Path,
    config_path: &std::path::Path,
    home: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
) -> Result<(String, bool), AppError> {
    if !src.is_file() {
        return Err(AppError::Message(format!(
            "未找到 SSH 配置文件: {}",
            src.display()
        )));
    }
    let (imported, skipped) = import_ssh_config_from_path(src, cfg, home)?;
    if imported.is_empty() {
        let msg = if skipped > 0 {
            format!("所有 {skipped} 个主机均已存在，未重复导入")
        } else {
            format!("未在 {} 中找到可导入的主机条目", src.display())
        };
        return Ok((msg, false));
    }

    let mut updated = raw_yaml.clone();
    for node in &imported {
        updated = append_node_preserving_comments(&updated, node);
    }
    let new_cfg = parse_config_str(&updated)?;
    let _ = backup_config(config_path);
    fs::write(config_path, &updated)?;
    let _ = enforce_permissions_600(config_path);
    *raw_yaml = updated;
    *cfg = new_cfg;

    let skipped_note = if skipped > 0 {
        format!("（跳过 {skipped} 个重复项）")
    } else {
        String::new()
    };
    Ok((
        format!(
            "从 {} 导入 {} 个主机{skipped_note}",
            src.display(),
            imported.len()
        ),
        true,
    ))
}

/// Handle key input while an import modal (`ChooseImport`, `ImportBase64`,
/// `ImportFilePath`, or `ImportSshConfigPath`) is active.
/// Returns `true` if configuration was modified.
#[allow(clippy::too_many_arguments)]
pub fn handle_import_io_key(
    key: KeyEvent,
    io_opt: &mut Option<IoPromptState>,
    view: &mut AppView,
    config_path: &std::path::Path,
    home: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    status_message: &mut Option<String>,
) -> bool {
    let Some(io_state) = io_opt.as_mut() else {
        *view = AppView::List;
        return false;
    };

    let mut modified = false;
    match io_state.mode {
        IoInputMode::ChooseImport => match key.code {
            KeyCode::Char('1') => {
                io_state.mode = IoInputMode::ImportBase64;
                io_state.prompt = "粘贴 Base64 字符串（将覆盖当前配置）:".to_string();
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Char('2') => {
                io_state.mode = IoInputMode::ImportFilePath;
                io_state.prompt = "请输入待导入 YAML 文件路径（将覆盖当前配置）:".to_string();
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Char('3') => {
                io_state.mode = IoInputMode::ImportSshConfigPath;
                io_state.prompt =
                    "请输入 OpenSSH Config 路径 (留空默认 ~/.ssh/config，将追加导入):".to_string();
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {}
        },
        IoInputMode::ImportBase64 => match key.code {
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            KeyCode::Enter => {
                match decode_config_base64(&io_state.input)
                    .and_then(|yaml| validate_config_str(&yaml).map(|c| (yaml, c)))
                {
                    Ok((yaml, new_cfg)) => {
                        modified = persist_imported_yaml(
                            yaml,
                            new_cfg,
                            config_path,
                            raw_yaml,
                            cfg,
                            "Base64 配置导入成功".to_string(),
                            status_message,
                        );
                    }
                    Err(e) => {
                        *status_message = Some(format!("导入失败: {e}"));
                    }
                }
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {
                edit_string_with_cursor(&mut io_state.input, &mut io_state.input_cursor, key);
            }
        },
        IoInputMode::ImportFilePath => match key.code {
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            KeyCode::Enter => {
                let src = expand_tilde(io_state.input.trim(), home);
                match fs::read_to_string(&src)
                    .map_err(AppError::from)
                    .and_then(|yaml| validate_config_str(&yaml).map(|c| (yaml, c)))
                {
                    Ok((yaml, new_cfg)) => {
                        modified = persist_imported_yaml(
                            yaml,
                            new_cfg,
                            config_path,
                            raw_yaml,
                            cfg,
                            format!("配置导入成功: {}", src.display()),
                            status_message,
                        );
                    }
                    Err(e) => {
                        *status_message = Some(format!("导入失败: {e}"));
                    }
                }
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {
                edit_string_with_cursor(&mut io_state.input, &mut io_state.input_cursor, key);
            }
        },
        IoInputMode::ImportSshConfigPath => match key.code {
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            KeyCode::Enter => {
                let src = if io_state.input.trim().is_empty() {
                    home.join(".ssh").join("config")
                } else {
                    expand_tilde(io_state.input.trim(), home)
                };
                match apply_ssh_config_import_from_path(&src, config_path, home, raw_yaml, cfg) {
                    Ok((msg, changed)) => {
                        modified = changed;
                        *status_message = Some(msg);
                    }
                    Err(e) => {
                        *status_message = Some(format!("导入失败: {e}"));
                    }
                }
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {
                edit_string_with_cursor(&mut io_state.input, &mut io_state.input_cursor, key);
            }
        },
        _ => {}
    }
    modified
}

#[allow(clippy::too_many_arguments)]
fn handle_io_key(
    key: KeyEvent,
    io_opt: &mut Option<IoPromptState>,
    view: &mut AppView,
    resolved: &ResolvedConfig,
    home: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    probe_mgr: &mut ProbeManager,
    mutation_state: &mut TuiMutationState,
    status_message: &mut Option<String>,
) {
    let Some(io_state) = io_opt.as_mut() else {
        *view = AppView::List;
        return;
    };

    if io_state.output_preview.is_some() {
        *io_opt = None;
        *view = AppView::List;
        return;
    }

    match io_state.mode {
        IoInputMode::ChooseExport
        | IoInputMode::ExportFilePath
        | IoInputMode::ExportSshConfigPath
        | IoInputMode::ShowBase64 => {
            handle_export_io_key(key, io_opt, view, home, raw_yaml, cfg, status_message);
        }
        IoInputMode::ChooseImport
        | IoInputMode::ImportBase64
        | IoInputMode::ImportFilePath
        | IoInputMode::ImportSshConfigPath => {
            if handle_import_io_key(
                key,
                io_opt,
                view,
                &resolved.path,
                home,
                raw_yaml,
                cfg,
                status_message,
            ) {
                mutation_state.invalidate_undo();
                probe_mgr.clear();
            }
        }
    }
}
