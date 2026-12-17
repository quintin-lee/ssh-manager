use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::history::HistoryEntry;
use crate::ssh::ConnectOptions;
use crate::t;
use crate::tui::app_state::{ConnectCtx, ConnectingInfo, ListUiState, MouseAction};
use crate::tui::render::{AppView, AuthPromptKind, WorkspaceLayout};
use crate::tui::session::{
    SessionCmd, SessionManager, SplitMode, SplitPane, TabStatus, WorkspaceFocus,
};
use crate::tui::tree::TreeRow;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::time::SystemTime;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPromptOutcome {
    Ignored,
    Submitted,
    Cancelled,
}

fn restore_auth_view(view: &mut AppView) {
    if *view == AppView::AuthPrompt {
        *view = AppView::List;
    }
}

/// Handle key events for the in-TUI interactive authentication / TOFU prompt modal.
pub fn handle_auth_prompt_key(
    key: KeyEvent,
    active_opt: &mut Option<crate::tui::app_state::ActiveAuthPrompt>,
    view: &mut AppView,
) -> AuthPromptOutcome {
    let Some(active) = active_opt.as_mut() else {
        restore_auth_view(view);
        return AuthPromptOutcome::Ignored;
    };

    match &active.modal.kind {
        AuthPromptKind::ConfirmHostKey { .. } => match key.code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                if let Some(taken) = active_opt.take() {
                    let _ = taken
                        .reply
                        .send(Ok(crate::tui::app_state::AuthPromptReply::Bool(true)));
                }
                restore_auth_view(view);
                AuthPromptOutcome::Submitted
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                if let Some(taken) = active_opt.take() {
                    let _ = taken
                        .reply
                        .send(Ok(crate::tui::app_state::AuthPromptReply::Bool(false)));
                }
                restore_auth_view(view);
                AuthPromptOutcome::Cancelled
            }
            _ => AuthPromptOutcome::Ignored,
        },
        AuthPromptKind::Secret { .. } | AuthPromptKind::Text { .. } => {
            let is_secret = matches!(active.modal.kind, AuthPromptKind::Secret { .. });
            if is_secret
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('t' | 'T'))
            {
                active.modal.reveal_secret = !active.modal.reveal_secret;
                return AuthPromptOutcome::Ignored;
            }
            match key.code {
                KeyCode::Enter => {
                    if let Some(taken) = active_opt.take() {
                        let val = taken.modal.input.as_str().to_string();
                        let _ = taken
                            .reply
                            .send(Ok(crate::tui::app_state::AuthPromptReply::Text(val)));
                    }
                    restore_auth_view(view);
                    AuthPromptOutcome::Submitted
                }
                KeyCode::Esc => {
                    if let Some(taken) = active_opt.take() {
                        let _ = taken
                            .reply
                            .send(Err(AppError::Message(t!("tui.user_cancelled_auth"))));
                    }
                    restore_auth_view(view);
                    AuthPromptOutcome::Cancelled
                }
                _ => {
                    active.modal.input.handle_edit_key(key);
                    AuthPromptOutcome::Ignored
                }
            }
        }
    }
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
    mouse_state: &mut crate::tui::app_state::MouseInteractionState,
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
                                    *status_message =
                                        Some(t!("ui.tab_closed", "id", closed.to_string()));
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
                        if let Some(crate::tui::tree::TreeRow::GroupHeader {
                            group,
                            collapsed,
                            ..
                        }) = tree_rows.get(clicked)
                        {
                            if *collapsed {
                                list_state.collapsed_groups.remove(group);
                            } else {
                                list_state.collapsed_groups.insert(group.clone());
                            }
                            mouse_state.last_sidebar_click = None;
                        } else {
                            let now = Instant::now();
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
                    u32::from(crate::tui::render::SIDEBAR_WIDTH_MIN_PCT),
                    u32::from(crate::tui::render::SIDEBAR_WIDTH_MAX_PCT),
                ) as u16;
                list_state.sidebar_width_pct = new_pct;
                let cols = crate::tui::render::compute_sidebar_width(layout.total_width, new_pct);
                *status_message = Some(t!(
                    "tui.sidebar_width_cols",
                    "new_pct",
                    new_pct.to_string(),
                    "cols",
                    cols.to_string()
                ));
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

/// Start background SSH connection task: wide non-native mode creates non-blocking connecting tab, other modes show cancellable full-screen overlay.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_ssh_connect(
    cctx: &ConnectCtx<'_>,
    node: &Node,
    term_area: Rect,
    native_pty: bool,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    use crate::ssh::establish_connection;
    use crate::tui::app_state::TuiPrompter;

    let want_tab = term_area.width >= 90 && !native_pty;
    let tab_id = want_tab.then(|| session_mgr.allocate_id());

    let node_clone_tab = node.clone();
    let node_clone_tab2 = node.clone();
    let node_clone_list = node.clone();
    let node_clone_async = node.clone();
    let cfg_clone = cctx.cfg.clone();
    let known_hosts = cctx.known_hosts_path.to_path_buf();
    let home_clone = cctx.home.to_path_buf();
    let tx = cctx.conn_tx.clone();
    let prompter = TuiPrompter {
        tx: cctx.auth_tx.clone(),
    };

    let opts = ConnectOptions::for_node(&node_clone_async);
    let join = cctx.rt.spawn(async move {
        let result = establish_connection(
            &cfg_clone,
            &node_clone_async,
            &known_hosts,
            &home_clone,
            &prompter,
            opts,
        )
        .await;

        let _ = tx.send(crate::tui::app_state::ConnectResultMsg {
            tab_id,
            node: node_clone_tab,
            native_pty,
            result,
        });
    });

    if let Some(id) = tab_id {
        session_mgr.add_connecting_tab(
            id,
            node_clone_tab2,
            term_area.width,
            term_area.height,
            join.abort_handle(),
        );
        list_state.connecting = Some(ConnectingInfo {
            node: node_clone_list,
            started_at: Instant::now(),
            native_pty,
            abort_handle: Some(join.abort_handle()),
        });
        *status_message = Some(t!("tui.connecting", "0", node.name));
    } else {
        list_state.connecting = Some(ConnectingInfo {
            node: node.clone(),
            started_at: Instant::now(),
            native_pty: true,
            abort_handle: Some(join.abort_handle()),
        });
        *status_message = Some(t!("tui.connecting", "0", node.name));
    }
}

/// Find and focus existing tab by node on session tree, otherwise initiate new connection.
#[allow(clippy::too_many_arguments)]
pub(crate) fn connect_or_focus_node(
    cctx: &ConnectCtx<'_>,
    node: &Node,
    term_area: Rect,
    native_pty: bool,
    _force_new_tab: bool,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    // 总是创建新连接，支持同一服务器多个并发会话
    // 如需切换到现有连接，使用 focus_existing_connection 快捷键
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

/// Parse history node entries into Node references in config.
pub fn resolve_history_node<'a>(cfg: &'a ConfigFile, entry: &HistoryEntry) -> Option<&'a Node> {
    cfg.nodes
        .iter()
        .find(|n| n.name == entry.name && n.host == entry.host)
        .or_else(|| cfg.nodes.iter().find(|n| n.name == entry.name))
}

/// 当前 Unix 时间戳（秒）。
pub fn current_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

use std::time::UNIX_EPOCH;
