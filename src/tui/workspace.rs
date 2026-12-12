use crate::t;
use crate::tui::app_state::ListUiState;
use crate::tui::render::{SIDEBAR_WIDTH_DEFAULT_PCT, SIDEBAR_WIDTH_MAX_PCT, SIDEBAR_WIDTH_MIN_PCT};
use crate::tui::session::{SessionManager, WorkspaceFocus};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Toggle the sidebar visibility and focus.
pub fn workspace_toggle_sidebar(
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
            "Left session tree shown".to_string()
        } else {
            "Left session tree hidden (press \\ or Ctrl+B to restore)".to_string()
        });
    }
}

/// Cycle the split layout mode.
pub fn workspace_toggle_split(
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    match session_mgr.cycle_split_mode() {
        Ok(mode) => {
            *status_message = Some(t!("tui.layout_mode", "0", mode.label()));
        }
        Err(msg) => {
            *status_message = Some(msg.to_string());
        }
    }
}

/// Swap the split panes.
pub fn workspace_swap_panes(session_mgr: &mut SessionManager, status_message: &mut Option<String>) {
    match session_mgr.swap_split_panes() {
        Ok(()) => {
            *status_message = Some("Swapped split panes".to_string());
        }
        Err(msg) => {
            *status_message = Some(msg.to_string());
        }
    }
}

/// Resize the sidebar width by a delta percentage.
pub fn workspace_resize_sidebar(
    list_state: &mut ListUiState,
    delta: i16,
    status_message: &mut Option<String>,
) {
    let next = (i16::try_from(list_state.sidebar_width_pct)
        .unwrap_or(SIDEBAR_WIDTH_DEFAULT_PCT as i16)
        + delta)
        .clamp(SIDEBAR_WIDTH_MIN_PCT as i16, SIDEBAR_WIDTH_MAX_PCT as i16);
    list_state.sidebar_width_pct = next as u16;
    *status_message = Some(format!("Left session tree width: {}%", list_state.sidebar_width_pct));
}

/// Toggle the compose/broadcast bar focus.
pub fn workspace_toggle_compose(
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    if !session_mgr.has_tabs() {
        *status_message = Some("Please open at least one session tab first".to_string());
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

/// Toggle terminal mouse capture.
pub fn workspace_toggle_mouse(list_state: &mut ListUiState, status_message: &mut Option<String>) {
    list_state.mouse_enabled = !list_state.mouse_enabled;
    *status_message = Some(if list_state.mouse_enabled {
        "Terminal mouse support enabled (wheel/click/drag-select copy)".to_string()
    } else {
        "Terminal mouse capture paused (convenient for native terminal word selection copy, press Alt+M to resume)".to_string()
    });
}

/// Handle global workspace shortcuts (sidebar, split, compose, tab cycling, etc.).
/// Returns `true` if the key was consumed.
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
            *status_message = Some(format!("Closed tab: {closed}"));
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
