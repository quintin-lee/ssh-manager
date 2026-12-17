use crate::config::model::Node;
use crate::error::AppError;
use crate::ssh::jump::ConnectedChain;
use crate::t;
use crate::tui::input::TextInput;
use crate::tui::render::{AuthPromptKind, AuthPromptModalState, SIDEBAR_WIDTH_DEFAULT_PCT};
use crate::tui::session::{SessionManager, SplitPane, WorkspaceFocus};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Information about the node being connected, used to display "Connecting..." status in full-screen mode / native PTY.
#[derive(Debug, Clone)]
pub struct ConnectingInfo {
    pub node: Node,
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
const AUTH_PROMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

pub struct TuiPrompter {
    pub tx: std::sync::mpsc::Sender<AuthPromptRequest>,
}

impl TuiPrompter {
    fn request(&self, kind: AuthPromptKind) -> Result<AuthPromptReply, AppError> {
        self.request_with_timeout(kind, AUTH_PROMPT_TIMEOUT)
    }

    fn request_with_timeout(
        &self,
        kind: AuthPromptKind,
        timeout: std::time::Duration,
    ) -> Result<AuthPromptReply, AppError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(AuthPromptRequest {
                kind,
                reply: reply_tx,
            })
            .map_err(|_| AppError::Message(t!("tui.auth_window_closed").to_string()))?;

        let recv_res = if tokio::runtime::Handle::try_current().is_ok_and(|h| {
            matches!(
                h.runtime_flavor(),
                tokio::runtime::RuntimeFlavor::MultiThread
            )
        }) {
            tokio::task::block_in_place(|| reply_rx.recv_timeout(timeout))
        } else {
            reply_rx.recv_timeout(timeout)
        };

        match recv_res {
            Ok(reply) => reply,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(AppError::Timeout(t!("tui.auth_prompt_timeout").to_string()))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(AppError::Message(
                t!("tui.auth_input_cancelled").to_string(),
            )),
        }
    }
}

impl crate::ssh::auth::InteractionPrompt for TuiPrompter {
    fn prompt_secret(&self, prompt: &str) -> Result<String, AppError> {
        match self.request(AuthPromptKind::Secret {
            prompt: prompt.to_string(),
        })? {
            AuthPromptReply::Text(s) => Ok(s),
            AuthPromptReply::Bool(_) => Err(AppError::Message(
                t!("tui.invalid_cred_response").to_string(),
            )),
        }
    }

    fn prompt_text(&self, prompt: &str) -> Result<String, AppError> {
        match self.request(AuthPromptKind::Text {
            prompt: prompt.to_string(),
        })? {
            AuthPromptReply::Text(s) => Ok(s),
            AuthPromptReply::Bool(_) => Err(AppError::Message(
                t!("tui.invalid_interactive_response").to_string(),
            )),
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

pub(crate) struct ConnectResultMsg {
    pub(crate) tab_id: Option<usize>,
    pub(crate) node: Node,
    pub(crate) native_pty: bool,
    pub(crate) result: Result<ConnectedChain, AppError>,
}

pub(crate) struct ConnectCtx<'a> {
    pub(crate) rt: &'a tokio::runtime::Runtime,
    pub(crate) conn_tx: &'a std::sync::mpsc::Sender<ConnectResultMsg>,
    pub(crate) auth_tx: &'a std::sync::mpsc::Sender<AuthPromptRequest>,
    pub(crate) cfg: &'a crate::config::model::ConfigFile,
    pub(crate) known_hosts_path: &'a Path,
    pub(crate) home: &'a Path,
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
    pub level: crate::tui::render::ToastLevel,
    pub text: String,
    pub expires_at: std::time::Instant,
}

impl StatusToast {
    pub fn new(level: crate::tui::render::ToastLevel, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
            expires_at: std::time::Instant::now() + Duration::from_secs(4),
        }
    }

    pub fn infer(text: impl Into<String>) -> Self {
        let s: String = text.into();
        let level = if s.contains("fail")
            || s.contains("error")
            || s.contains("reject")
            || s.contains("exception")
        {
            crate::tui::render::ToastLevel::Error
        } else if s.contains("cannot")
            || s.contains("please")
            || s.contains("not allowed")
            || s.contains("warning")
            || s.contains("cancel")
        {
            crate::tui::render::ToastLevel::Warn
        } else if s.contains("success")
            || s.contains("copied")
            || s.contains("saved")
            || s.contains("exported")
            || s.contains("opened")
            || s.contains("broadcast")
            || s.contains("deleted")
            || s.contains("undone")
        {
            crate::tui::render::ToastLevel::Success
        } else {
            crate::tui::render::ToastLevel::Info
        };
        Self::new(level, s)
    }
}

#[derive(Debug, Clone, Default)]
pub struct MouseInteractionState {
    pub last_sidebar_click: Option<(usize, std::time::Instant)>,
    pub drag_pane: Option<SplitPane>,
    pub drag_anchor: Option<crate::tui::terminal::TermPos>,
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
    pub sort_mode: crate::tui::filter::SortMode,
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
            sort_mode: crate::tui::filter::SortMode::Group,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListPlainShortcut {
    FocusExistingTab,
    OpenConfigMenu,
}

/// Resolve plain-character shortcuts that are only valid on the sidebar list view.
/// Returns `None` when modifiers are held or when an input context (search box,
/// compose bar, terminal) should receive the key instead.
pub fn list_view_plain_shortcut(
    key: KeyEvent,
    list_state: &ListUiState,
    session_mgr: &SessionManager,
) -> Option<ListPlainShortcut> {
    if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    if list_state.searching || session_mgr.focus != WorkspaceFocus::Sidebar {
        return None;
    }
    match key.code {
        KeyCode::Char('g' | 'G') => Some(ListPlainShortcut::FocusExistingTab),
        KeyCode::Char(',') => Some(ListPlainShortcut::OpenConfigMenu),
        _ => None,
    }
}

pub fn handle_list_key_event(
    state: &mut ListUiState,
    key: KeyEvent,
    tree_rows: &[crate::tui::tree::TreeRow],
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
        return (ListCommand::RefreshProbes, Some(t!("tui.refreshing_probe")));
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
            t!("tui.sidebar_shown")
        } else {
            t!("tui.sidebar_hidden")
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
                Some(crate::tui::tree::TreeRow::GroupHeader {
                    group, collapsed, ..
                }) => {
                    if !collapsed {
                        state.collapsed_groups.insert(group.clone());
                    }
                }
                Some(crate::tui::tree::TreeRow::Node {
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
            if let Some(crate::tui::tree::TreeRow::GroupHeader {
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
                Some(crate::tui::tree::TreeRow::GroupHeader {
                    group, collapsed, ..
                }) => {
                    if *collapsed {
                        state.collapsed_groups.remove(group);
                    } else {
                        state.collapsed_groups.insert(group.clone());
                    }
                }
                Some(crate::tui::tree::TreeRow::Node {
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
                (ListCommand::None, Some(t!("ui.delete_mode_cancelled")))
            } else if !state.filter.is_empty() || state.group_filter.is_some() {
                state.filter.clear();
                state.group_filter = None;
                state.selected_idx = 0;
                state.scroll_offset = 0;
                (ListCommand::None, Some(t!("ui.filter_cleared")))
            } else {
                (ListCommand::None, None)
            }
        }
        KeyCode::Enter => {
            if let Some(crate::tui::tree::TreeRow::GroupHeader {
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
                crate::tui::tree::visible_node_at_row(tree_rows, state.selected_idx)
                    .map(|v| v.original_id);
            state.sort_mode = state.sort_mode.next();
            (
                ListCommand::None,
                Some(t!("tui.sort_mode", "0", state.sort_mode.label())),
            )
        }
        KeyCode::Char('d' | 'D') => {
            if matches!(
                tree_rows.get(state.selected_idx),
                Some(crate::tui::tree::TreeRow::GroupHeader { .. })
            ) {
                (ListCommand::None, Some(t!("tui.delete_select_node")))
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
            state.sidebar_width_pct = state.sidebar_width_pct.saturating_sub(3).clamp(
                crate::tui::render::SIDEBAR_WIDTH_MIN_PCT,
                crate::tui::render::SIDEBAR_WIDTH_MAX_PCT,
            );
            (
                ListCommand::None,
                Some(t!(
                    "tui.sidebar_width",
                    "0",
                    state.sidebar_width_pct.to_string()
                )),
            )
        }
        KeyCode::Char('>' | '+' | '=') => {
            state.sidebar_width_pct = (state.sidebar_width_pct + 3).clamp(
                crate::tui::render::SIDEBAR_WIDTH_MIN_PCT,
                crate::tui::render::SIDEBAR_WIDTH_MAX_PCT,
            );
            (
                ListCommand::None,
                Some(t!(
                    "tui.sidebar_width",
                    "0",
                    state.sidebar_width_pct.to_string()
                )),
            )
        }
        KeyCode::Char('0') => {
            state.sidebar_width_pct = SIDEBAR_WIDTH_DEFAULT_PCT;
            (
                ListCommand::None,
                Some(t!(
                    "tui.sidebar_reset_width",
                    "pct",
                    SIDEBAR_WIDTH_DEFAULT_PCT.to_string()
                )),
            )
        }
        KeyCode::Char('q' | 'Q') => (ListCommand::Quit, None),
        _ => (ListCommand::None, None),
    }
}

pub fn resolve_history_node<'a>(
    cfg: &'a crate::config::model::ConfigFile,
    entry: &crate::history::HistoryEntry,
) -> Option<&'a Node> {
    cfg.nodes
        .iter()
        .find(|n| n.name == entry.name && n.host == entry.host)
        .or_else(|| cfg.nodes.iter().find(|n| n.name == entry.name))
}

pub fn current_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui_prompter_request_timeout_is_bounded() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let prompter = TuiPrompter { tx };
        let started = std::time::Instant::now();
        let err = prompter
            .request_with_timeout(
                AuthPromptKind::Text {
                    prompt: "OTP: ".to_string(),
                },
                std::time::Duration::from_millis(20),
            )
            .unwrap_err();
        assert!(
            matches!(err, AppError::Timeout(_)),
            "unexpected error: {err:?}"
        );
        assert!(started.elapsed() >= std::time::Duration::from_millis(15));
    }
}
