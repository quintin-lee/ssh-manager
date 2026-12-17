use crate::ssh::sftp::format_byte_size;
use crate::t;
use crate::tui::input::TextInput;
use crate::tui::sftp::model::{
    FileItem, SftpModalState, SftpPane, SftpPromptMode, SftpPromptState,
};
use crate::tui::sftp::ui_helpers::{centered_rect_bounded, pane_grid};
use crate::tui::theme::ThemePalette;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Gauge, List, ListItem, Paragraph};
use ratatui::Frame;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

/// Handle key navigation, filtering, file management, and transfer triggers inside `AppView::Sftp`.
pub fn handle_sftp_key(
    key: KeyEvent,
    state: &mut SftpModalState,
    view: &mut crate::tui::render::AppView,
    status_message: &mut Option<String>,
) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if (ctrl && matches!(key.code, KeyCode::Char('c' | 'C')))
        || matches!(key.code, KeyCode::Char('X'))
    {
        if state.has_active_job() {
            state.cancel_flag.store(true, Ordering::Relaxed);
            state.status_line = Some(t!("tui.sftp_cancelling"));
        } else if ctrl {
            state.shutdown();
            *view = crate::tui::render::AppView::List;
        }
        return;
    }

    if ctrl && matches!(key.code, KeyCode::Char('r' | 'R')) {
        state.reload_local();
        let cwd = state.remote_cwd.clone();
        state.send_cmd(super::SftpWorkerCmd::ListRemote(cwd));
        state.status_line = Some(t!("tui.sftp_refreshing"));
        return;
    }

    if let Some(mut prompt) = state.prompt.take() {
        match key.code {
            KeyCode::Esc => {
                state.status_line = Some(t!("ui.sftp.operation_cancelled"));
                return;
            }
            KeyCode::Enter => {
                crate::tui::sftp::ui::execute_sftp_prompt(state, prompt, status_message);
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
                if let Some(completed) = crate::tui::sftp::ui_helpers::complete_goto_path(
                    prompt.pane,
                    prompt.input.as_str(),
                    state,
                ) {
                    prompt.input.set(completed);
                }
                state.prompt = Some(prompt);
                return;
            }
            _ => {
                if let SftpPromptMode::ConfirmDelete { .. } = prompt.mode {
                    if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                        prompt.input.set("yes");
                        crate::tui::sftp::ui::execute_sftp_prompt(state, prompt, status_message);
                        return;
                    }
                    if matches!(key.code, KeyCode::Char('n' | 'N')) {
                        state.status_line = Some(t!("ui.sftp.deletion_cancelled"));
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

    let focus = state.focus;
    if state.filter_state(focus).searching {
        let len = state.visible_entries(focus).len();
        match key.code {
            KeyCode::Esc => {
                if !state.filter_state(focus).filter.is_empty() {
                    state.filter_state_mut(focus).filter.clear();
                    *state.cursor_mut(focus) = 0;
                } else {
                    state.filter_state_mut(focus).searching = false;
                }
            }
            KeyCode::Enter => {
                state.filter_state_mut(focus).searching = false;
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
                if state.filter_state_mut(focus).filter.handle_edit_key(key) {
                    self_reset_cursors(state);
                }
            }
        }
        return;
    }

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
            if !state.filter_state(focus).filter.is_empty() {
                state.filter_state_mut(focus).filter.clear();
                self_reset_cursors(state);
            } else if state.has_active_job() {
                state.cancel_flag.store(true, Ordering::Relaxed);
                state.status_line = Some(t!("tui.sftp_cancelling"));
            } else {
                state.shutdown();
                *view = crate::tui::render::AppView::List;
            }
        }
        KeyCode::Char('q' | 'Q') => {
            if !state.filter_state(focus).filter.is_empty() {
                state.filter_state_mut(focus).filter.clear();
                self_reset_cursors(state);
            } else {
                state.shutdown();
                *view = crate::tui::render::AppView::List;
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
            state.filter_state_mut(focus).show_hidden = !state.filter_state(focus).show_hidden;
            clamp_pane_cursors(state);
        }
        KeyCode::Char('/') => {
            state.filter_state_mut(focus).searching = true;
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
            trigger_pane_transfer(state, true, true, status_message);
        }
        KeyCode::Char('S') => {
            trigger_sync_transfer(state, status_message);
        }
        KeyCode::Char('e' | 'E') => {
            if focus != SftpPane::Remote {
                state.status_line = Some(t!("ui.sftp.quick_edit_hint"));
            } else if let Some(item) = current_item {
                if item.is_dir {
                    state.status_line = Some(t!("ui.sftp.cannot_edit_dir"));
                } else if item.size > crate::tui::sftp::worker::MAX_EDIT_FILE_BYTES {
                    state.status_line = Some(t!(
                        "tui.sftp.file_too_large_edit",
                        "size",
                        format_byte_size(item.size)
                    ));
                } else {
                    let remote_path = crate::ssh::sftp::remote_join(&state.remote_cwd, &item.name);
                    state.status_line =
                        Some(t!("tui.sftp_prepare_edit", "remote_path", remote_path));
                    state.send_cmd(super::SftpWorkerCmd::PrepareEdit { remote_path });
                }
            }
        }
        KeyCode::Char('u' | 'U') | KeyCode::F(5) => {
            trigger_pane_transfer(state, false, false, status_message);
        }
        KeyCode::Char('n' | 'N') => {
            state.prompt = Some(SftpPromptState::new(
                focus,
                SftpPromptMode::Mkdir,
                TextInput::default(),
            ));
        }
        KeyCode::Char('m' | 'M') => {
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
            if let Some(item) = current_item {
                state.prompt = Some(SftpPromptState::new(
                    focus,
                    SftpPromptMode::Chmod {
                        target: item.name.clone(),
                    },
                    TextInput::new(format!("{:03o}", item.permissions & 0o777)),
                ));
            }
        }
        KeyCode::Char('o' | 'O') => {
            if let Some(item) = current_item {
                state.prompt = Some(SftpPromptState::new(
                    focus,
                    SftpPromptMode::Chmod {
                        target: item.name.clone(),
                    },
                    TextInput::new(format!("{:03o}", item.permissions & 0o777)),
                ));
            }
        }
        KeyCode::Char('d' | 'D') => {
            let mut targets: Vec<String> = match focus {
                SftpPane::Local => state
                    .local_selected
                    .iter()
                    .cloned()
                    .chain(
                        state
                            .visible_entries(focus)
                            .get(match focus {
                                SftpPane::Local => state.local_cursor,
                                SftpPane::Remote => state.remote_cursor,
                            })
                            .map(|i| i.name.clone()),
                    )
                    .collect(),
                SftpPane::Remote => state
                    .remote_selected
                    .iter()
                    .cloned()
                    .chain(
                        state
                            .visible_entries(focus)
                            .get(match focus {
                                SftpPane::Local => state.local_cursor,
                                SftpPane::Remote => state.remote_cursor,
                            })
                            .map(|i| i.name.clone()),
                    )
                    .collect(),
            };
            let mut seen = std::collections::HashSet::new();
            targets.retain(|name| seen.insert(name.clone()));
            if !targets.is_empty() {
                state.prompt = Some(SftpPromptState::new(
                    focus,
                    SftpPromptMode::ConfirmDelete { targets },
                    TextInput::new("yes"),
                ));
            }
        }
        KeyCode::Char('g' | 'G') => {
            open_goto_path_prompt(state, focus);
        }
        KeyCode::Char('z' | 'Z') => {
            state.filter_state_mut(focus).show_hidden = !state.filter_state(focus).show_hidden;
            clamp_pane_cursors(state);
        }
        _ => {}
    }
}

/// Build the SFTP modal layout rectangles for a given terminal area.
pub fn compute_sftp_layout(
    area: Rect,
    state: &SftpModalState,
) -> crate::tui::sftp::model::SftpLayoutRects {
    let header = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: 3,
    };
    let body_top = area.y + 5;
    let body_h = area.height.saturating_sub(8);
    let pane_grid = pane_grid(
        Rect {
            x: area.x,
            y: body_top,
            width: area.width,
            height: body_h,
        },
        state.focus,
    );
    let bottom = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(3),
        width: area.width,
        height: 3,
    };
    let (local_list, local_status) = pane_inner_parts(pane_grid.local_pane);
    let (remote_list, remote_status) = pane_inner_parts(pane_grid.remote_pane);
    crate::tui::sftp::model::SftpLayoutRects {
        header,
        local_pane: pane_grid.local_pane,
        remote_pane: pane_grid.remote_pane,
        local_list,
        remote_list,
        local_status,
        remote_status,
        bottom,
    }
}

/// Compress path within specified column width: keep tail when too long (filename/remote dir more recognizable),
/// collapse head with `…`, e.g. `/var/folders/xx/…/.tmpAbC`.
pub(crate) fn truncate_path_to_width(path: &str, max_width: usize) -> String {
    let total = crate::tui::render::display_width(path);
    if total <= max_width {
        return path.to_string();
    }
    // 需要为省略号留出位置；空间不够时退化为按显示宽度平价截断。
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let keep = max_width - 1;
    let tail: String = path
        .chars()
        .rev()
        .scan(0usize, |w, ch| {
            let cw = ch.width().unwrap_or(0);
            if *w + cw > keep {
                None
            } else {
                *w += cw;
                Some(ch)
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

fn pane_inner_parts(pane_rect: Rect) -> (Rect, Rect) {
    let list = Rect {
        x: pane_rect.x,
        y: pane_rect.y,
        width: pane_rect.width,
        height: pane_rect.height.saturating_sub(1),
    };
    let status = Rect {
        x: pane_rect.x,
        y: pane_rect
            .y
            .saturating_add(pane_rect.height.saturating_sub(1)),
        width: pane_rect.width,
        height: 1,
    };
    (list, status)
}

/// Handle SFTP mouse events (clicks/scroll within panes).
pub fn handle_sftp_mouse(mouse: MouseEvent, area: Rect, state: &mut SftpModalState) {
    let rects = compute_sftp_layout(area, state);
    match mouse.kind {
        MouseEventKind::Down(btn) => {
            match btn {
                MouseButton::Left => {
                    let now = Instant::now();
                    // Click at row 4 (above local pane list) navigates to parent directory.
                    if mouse.row == rects.local_pane.y.saturating_sub(1) {
                        state.focus = SftpPane::Local;
                        state.navigate_local(
                            state
                                .local_dir
                                .parent()
                                .unwrap_or(&state.local_dir)
                                .to_path_buf(),
                            None,
                        );
                        return;
                    }
                    // Determine which pane was clicked.
                    if rects.local_pane.contains((mouse.column, mouse.row).into()) {
                        let pane = SftpPane::Local;
                        let rel_y = mouse.row.saturating_sub(rects.local_list.y);
                        let len = state.visible_entries(pane).len();
                        if rel_y < len as u16 {
                            state.focus = pane;
                            state.local_cursor = rel_y as usize;
                            // Double-click to enter directory.
                            if let Some((_, last_y, last_time)) = state.last_mouse_click {
                                if last_y == rel_y as usize
                                    && now.duration_since(last_time) < Duration::from_millis(300)
                                {
                                    let item = state.visible_entries(pane)[rel_y as usize].clone();
                                    if item.is_dir {
                                        let p = state.local_dir.join(&item.name);
                                        state.navigate_local(p, None);
                                    }
                                }
                            }
                            state.last_mouse_click = Some((pane, rel_y as usize, now));
                        }
                    } else if rects.remote_pane.contains((mouse.column, mouse.row).into()) {
                        let pane = SftpPane::Remote;
                        let rel_y = mouse.row.saturating_sub(rects.remote_list.y);
                        let len = state.visible_entries(pane).len();
                        if rel_y < len as u16 {
                            state.focus = pane;
                            state.remote_cursor = rel_y as usize;
                            state.last_mouse_click = Some((pane, rel_y as usize, now));
                        }
                    }
                }
                MouseButton::Right => {
                    // Right-click context menu placeholder.
                }
                _ => {}
            }
        }
        MouseEventKind::ScrollDown => {
            let len = state.visible_entries(state.focus).len();
            let c = state.cursor_mut(state.focus);
            *c = (*c + 5).min(len.saturating_sub(1));
        }
        MouseEventKind::ScrollUp => {
            let c = state.cursor_mut(state.focus);
            *c = c.saturating_sub(5);
        }
        _ => {}
    }
}

/// Render the SFTP dual-panel file manager modal.
pub fn render_sftp_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &SftpModalState,
    theme: &ThemePalette,
) {
    let rects = compute_sftp_layout(area, state);
    frame.render_widget(Clear, area);

    // Header bar.
    let status_text = if state.connecting {
        t!("tui.sftp_connecting")
    } else {
        t!("tui.sftp_ready")
    };
    let reuse_tag = if state.reused_tab {
        t!("ui.sftp.reused_session")
    } else {
        String::new()
    };
    // Path length varies greatly across platforms (macOS temp dir can reach /var/folders/...),
    // if not reserving width for status tail, tail "Ready / Reused session" will all be cropped.
    // Therefore allocate budget for local/remote paths by available width, truncate excess with ellipsis.
    let header_inner = rects.header.width.saturating_sub(2) as usize;
    let node_tag_width =
        crate::tui::render::display_width(&format!(" {} ↔ {} ", state.node_name, state.node_addr));
    let tail_width = crate::tui::render::display_width(&format!(
        "   Local: {}   Remote: {}   {} {}",
        "", "", status_text, reuse_tag
    ));
    let path_budget = header_inner
        .saturating_sub(node_tag_width)
        .saturating_sub(tail_width);
    let local_txt = truncate_path_to_width(&state.local_dir.display().to_string(), path_budget / 2);
    let remote_txt = truncate_path_to_width(&state.remote_cwd, path_budget / 2);
    let header_lines = vec![Line::from(vec![
        Span::styled(
            format!(" {} ↔ {} ", state.node_name, state.node_addr),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "   Local: {}   Remote: {}   {} {}",
            local_txt, remote_txt, status_text, reuse_tag
        )),
    ])];
    frame.render_widget(
        Paragraph::new(header_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(t!("tui.sftp_title")),
        ),
        rects.header,
    );

    // Panes.
    render_sftp_pane(
        frame,
        rects.local_pane,
        rects.local_list,
        rects.local_status,
        SftpPane::Local,
        state,
        theme,
    );
    render_sftp_pane(
        frame,
        rects.remote_pane,
        rects.remote_list,
        rects.remote_status,
        SftpPane::Remote,
        state,
        theme,
    );

    // Bottom status.
    let status_text = state.status_line.as_deref().unwrap_or("");
    frame.render_widget(
        Paragraph::new(status_text).block(
            Block::default()
                .borders(Borders::TOP)
                .title(t!("tui.sftp_status")),
        ),
        rects.bottom,
    );

    // Prompt overlay.
    if let Some(prompt) = &state.prompt {
        render_sftp_prompt_overlay(frame, area, prompt, theme);
    }

    // Progress overlay.
    if let Some(progress) = &state.progress {
        render_transfer_overlay(frame, area, progress, state, theme);
    }
}

fn render_sftp_pane(
    frame: &mut Frame<'_>,
    _pane_rect: Rect,
    list_rect: Rect,
    status_rect: Rect,
    pane: SftpPane,
    state: &SftpModalState,
    theme: &ThemePalette,
) {
    let title = match pane {
        SftpPane::Local => t!("tui.sftp_local"),
        SftpPane::Remote => t!("tui.sftp_remote"),
    };
    let items = state.visible_entries(pane);
    let cursor = state.cursor(pane);
    let list_items: Vec<ListItem> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let selected = i == cursor;
            let style = if selected {
                Style::default().bg(theme.sel_bg).fg(theme.accent)
            } else if item.is_dir {
                Style::default().fg(theme.cyan)
            } else {
                Style::default()
            };
            let prefix = if item.is_dir { "📁 " } else { "📄 " };
            ListItem::new(Line::from(Span::styled(
                format!("{}{}", prefix, item.name),
                style,
            )))
        })
        .collect();

    let list = List::new(list_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(title),
        )
        .highlight_style(Style::default().bg(theme.sel_bg));
    frame.render_widget(list, list_rect);

    let status_text = match pane {
        SftpPane::Local => t!("tui.sftp_local_count", "0", items.len().to_string()),
        SftpPane::Remote => t!("tui.sftp_remote_count", "0", items.len().to_string()),
    };
    frame.render_widget(
        Paragraph::new(status_text).block(Block::default().borders(Borders::TOP)),
        status_rect,
    );
}

fn render_transfer_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    progress: &crate::ssh::sftp::TransferProgress,
    state: &SftpModalState,
    theme: &ThemePalette,
) {
    let rect = centered_rect_bounded(area, 60, 20);
    frame.render_widget(Clear, rect);
    let gauge = Gauge::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(t!("tui.sftp_progress"))
                .border_type(BorderType::Rounded),
        )
        .style(Style::default().fg(theme.accent))
        .ratio(if progress.file_total > 0 {
            progress.file_bytes as f64 / progress.file_total as f64
        } else {
            0.0
        });
    frame.render_widget(gauge, rect);
    let job = state.active_job();
    if let Some(job) = job {
        let speed = job.speed_bps;
        let eta = job.eta_secs.unwrap_or(0);
        let queued = state.queued_count();
        let info = t!(
            "tui.sftp_speed",
            "0",
            speed.to_string(),
            "1",
            eta.to_string(),
            "2",
            queued.to_string()
        );
        frame.render_widget(
            Paragraph::new(info),
            Rect {
                x: rect.x,
                y: rect.y.saturating_add(rect.height.saturating_sub(2)),
                width: rect.width,
                height: 1,
            },
        );
    }
}

fn render_sftp_prompt_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    prompt: &SftpPromptState,
    theme: &ThemePalette,
) {
    let rect = centered_rect_bounded(area, 70, 12);
    frame.render_widget(Clear, rect);
    let lines = vec![
        Line::from(Span::styled(
            match prompt.mode {
                SftpPromptMode::Mkdir => t!("tui.sftp_mkdir"),
                SftpPromptMode::Rename { ref old_name } => {
                    t!("tui.sftp_rename", "0", old_name.clone())
                }
                SftpPromptMode::Chmod { ref target } => t!("tui.sftp_chmod", "0", target.clone()),
                SftpPromptMode::GotoPath => t!("tui.sftp_goto"),
                SftpPromptMode::ConfirmDelete { ref targets } => {
                    t!("tui.sftp_confirm_delete", "0", targets.len().to_string())
                }
            },
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!("{} {}", prompt.input.as_str(), text_cursor_spans(prompt)),
            Style::default(),
        )),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded),
        ),
        rect,
    );
}

fn text_cursor_spans(_prompt: &SftpPromptState) -> Span<'static> {
    Span::styled("", Style::default().add_modifier(Modifier::REVERSED))
}

fn execute_sftp_prompt(
    state: &mut SftpModalState,
    prompt: SftpPromptState,
    status_message: &mut Option<String>,
) {
    let prompt_pane = prompt.pane;
    match prompt.mode {
        SftpPromptMode::Mkdir => {
            let name = prompt.input.as_str().trim().to_string();
            if !name.is_empty() {
                match state.focus {
                    SftpPane::Local => {
                        let p = state.local_dir.join(&name);
                        if std::fs::create_dir_all(&p).is_ok() {
                            state.reload_local();
                            *status_message = Some(t!("tui.sftp_creating_local_dir", "name", name));
                        } else {
                            *status_message =
                                Some(t!("tui.sftp_create_local_dir_failed", "name", name));
                        }
                    }
                    SftpPane::Remote => {
                        let remote_path = if state.remote_cwd == "/" {
                            format!("/{}", name)
                        } else {
                            format!("{}/{}", state.remote_cwd, name)
                        };
                        state.send_cmd(super::SftpWorkerCmd::MkdirRemote(remote_path));
                        *status_message = Some(t!("tui.sftp_creating_dir", "name", name));
                    }
                }
            }
        }
        SftpPromptMode::Rename { old_name } => {
            let new_name = prompt.input.as_str().trim().to_string();
            if !new_name.is_empty() && new_name != old_name {
                let old_path = if state.remote_cwd == "/" {
                    format!("/{}", old_name)
                } else {
                    format!("{}/{}", state.remote_cwd, old_name)
                };
                let new_path = if state.remote_cwd == "/" {
                    format!("/{}", new_name)
                } else {
                    format!("{}/{}", state.remote_cwd, new_name)
                };
                state.send_cmd(super::SftpWorkerCmd::RenameRemote {
                    old: old_path,
                    new: new_path,
                });
                *status_message = Some(t!(
                    "tui.sftp_renaming",
                    "old_name",
                    old_name,
                    "new_name",
                    new_name
                ));
            }
        }
        SftpPromptMode::Chmod { target } => {
            let mode_str = prompt.input.as_str().trim();
            if let Ok(mode) = u32::from_str_radix(mode_str, 8) {
                let path = if state.remote_cwd == "/" {
                    format!("/{}", target)
                } else {
                    format!("{}/{}", state.remote_cwd, target)
                };
                state.send_cmd(super::SftpWorkerCmd::ChmodRemote {
                    path: path.clone(),
                    mode,
                });
                *status_message = Some(t!(
                    "tui.sftp_changing_mode",
                    "path",
                    path,
                    "0",
                    format!("{:03o}", mode)
                ));
            }
        }
        SftpPromptMode::GotoPath => {
            let path = prompt.input.as_str().trim().to_string();
            if !path.is_empty() {
                state.focus = prompt.pane;
                match prompt.pane {
                    SftpPane::Local => {
                        let p = state.local_dir.join(&path);
                        state.navigate_local(p, None);
                    }
                    SftpPane::Remote => {
                        state.navigate_remote(path.clone(), None);
                    }
                }
                *status_message = Some(t!("tui.sftp_goto_path", "path", path));
            }
        }
        SftpPromptMode::ConfirmDelete { targets } => {
            let confirm = prompt.input.as_str().trim();
            if confirm.eq_ignore_ascii_case("yes") {
                match prompt_pane {
                    SftpPane::Local => {
                        for name in &targets {
                            let p = state.local_dir.join(name);
                            if let Ok(meta) = std::fs::symlink_metadata(&p) {
                                if meta.is_dir() && !meta.file_type().is_symlink() {
                                    let _ = std::fs::remove_dir_all(&p);
                                } else {
                                    let _ = std::fs::remove_file(&p);
                                }
                            }
                        }
                        state.reload_local();
                        *status_message =
                            Some(t!("tui.sftp_deleting", "0", targets.len().to_string()));
                    }
                    SftpPane::Remote => {
                        let remote_targets: Vec<String> = targets
                            .iter()
                            .map(|t| {
                                if state.remote_cwd == "/" {
                                    format!("/{}", t)
                                } else {
                                    format!("{}/{}", state.remote_cwd, t)
                                }
                            })
                            .collect();
                        state.send_cmd(super::SftpWorkerCmd::DeleteRemote(remote_targets));
                        *status_message =
                            Some(t!("tui.sftp_deleting", "0", targets.len().to_string()));
                    }
                }
            }
        }
    }
    state.prompt = None;
}

fn open_goto_path_prompt(state: &mut SftpModalState, focus: SftpPane) {
    let current = match focus {
        SftpPane::Local => state.local_dir.display().to_string(),
        SftpPane::Remote => state.remote_cwd.clone(),
    };
    state.prompt = Some(SftpPromptState::new(
        focus,
        SftpPromptMode::GotoPath,
        TextInput::new(&current),
    ));
}

fn self_reset_cursors(state: &mut SftpModalState) {
    let len = state.visible_entries(state.focus).len();
    if len == 0 {
        *state.cursor_mut(state.focus) = 0;
    } else {
        let cursor = state.cursor_mut(state.focus);
        *cursor = (*cursor).min(len - 1);
    }
}

fn clamp_pane_cursors(state: &mut SftpModalState) {
    for pane in [SftpPane::Local, SftpPane::Remote] {
        let len = state.visible_entries(pane).len();
        let cursor = state.cursor_mut(pane);
        *cursor = if len == 0 { 0 } else { (*cursor).min(len - 1) };
    }
}

fn enter_sftp_item(state: &mut SftpModalState, pane: SftpPane, item: &FileItem) {
    match pane {
        SftpPane::Local => {
            if item.is_dir {
                let p = state.local_dir.join(&item.name);
                state.navigate_local(p, None);
            }
        }
        SftpPane::Remote => {
            if item.is_dir {
                let path = crate::ssh::sftp::remote_join(&state.remote_cwd, &item.name);
                state.navigate_remote(path, None);
            }
        }
    }
}

fn navigate_parent_dir(state: &mut SftpModalState, pane: SftpPane) {
    match pane {
        SftpPane::Local => {
            if let Some(parent) = state.local_dir.parent() {
                state.navigate_local(parent.to_path_buf(), None);
            }
        }
        SftpPane::Remote => {
            if state.remote_cwd != "/" {
                let parent = crate::ssh::sftp::remote_parent(&state.remote_cwd);
                state.navigate_remote(parent, None);
            }
        }
    }
}

fn navigate_home_dir(state: &mut SftpModalState, pane: SftpPane) {
    match pane {
        SftpPane::Local => {
            if let Ok(home) = std::env::var("HOME") {
                state.navigate_local(std::path::PathBuf::from(home), None);
            }
        }
        SftpPane::Remote => {
            state.navigate_remote(state.remote_home.clone(), None);
        }
    }
}

fn navigate_prev_dir(state: &mut SftpModalState, pane: SftpPane) {
    match pane {
        SftpPane::Local => {
            if let Some(prev) = state.local_prev_dir.clone() {
                state.navigate_local(prev, None);
            }
        }
        SftpPane::Remote => {
            if let Some(prev) = state.remote_prev_dir.clone() {
                state.navigate_remote(prev, None);
            }
        }
    }
}

fn trigger_pane_transfer(
    state: &mut SftpModalState,
    upload: bool,
    resume: bool,
    status_message: &mut Option<String>,
) {
    let pane = state.focus;
    let cursor_pos = state.cursor(pane);

    // Auto-select current item if nothing selected.
    let current_item_name: Option<String> = state
        .visible_entries(pane)
        .get(cursor_pos)
        .map(|i| i.name.clone());
    {
        let selected = state.selected_mut(pane);
        if selected.is_empty() {
            if let Some(name) = current_item_name {
                selected.insert(name);
            }
        }
    }

    let selected_names: Vec<String> = {
        let selected = state.selected_mut(pane);
        if selected.is_empty() {
            *status_message = Some(t!("tui.sftp_select_file"));
            return;
        }
        selected.iter().cloned().collect()
    };

    let job_id = state.allocate_job(
        if upload {
            crate::tui::sftp::model::TransferDirection::Upload
        } else {
            crate::tui::sftp::model::TransferDirection::Download
        },
        if upload {
            t!("tui.sftp_upload")
        } else {
            t!("tui.sftp_download")
        },
        resume,
    );

    let transfer_items: Vec<(std::path::PathBuf, String)> = selected_names
        .iter()
        .map(|name| match pane {
            SftpPane::Local => (state.local_dir.join(name), name.clone()),
            SftpPane::Remote => (
                std::path::PathBuf::from(name),
                crate::ssh::sftp::remote_join(&state.remote_cwd, name),
            ),
        })
        .collect();

    let item_count = transfer_items.len();
    if upload {
        state.send_cmd(super::SftpWorkerCmd::Upload {
            job_id,
            items: transfer_items,
            resume,
        });
        *status_message = Some(t!(
            "tui.sftp_uploading_files",
            "item_count",
            item_count.to_string()
        ));
    } else {
        let remote_items: Vec<(String, std::path::PathBuf)> = selected_names
            .iter()
            .map(|name| {
                (
                    crate::ssh::sftp::remote_join(&state.remote_cwd, name),
                    state.local_dir.join(name),
                )
            })
            .collect();
        let remote_count = remote_items.len();
        state.send_cmd(super::SftpWorkerCmd::Download {
            job_id,
            items: remote_items,
            resume,
        });
        *status_message = Some(t!(
            "tui.sftp_downloading_files",
            "remote_count",
            remote_count.to_string()
        ));
    }

    state.selected_mut(pane).clear();
}

fn trigger_sync_transfer(state: &mut SftpModalState, status_message: &mut Option<String>) {
    let pane = state.focus;
    let (local_dir, remote_dir) = match pane {
        SftpPane::Local => (
            state.local_dir.clone(),
            crate::ssh::sftp::remote_join(&state.remote_cwd, "."),
        ),
        SftpPane::Remote => (
            state.local_dir.clone(),
            crate::ssh::sftp::remote_join(&state.remote_cwd, "."),
        ),
    };
    let (direction, label, desc) = match pane {
        SftpPane::Local => (
            crate::tui::sftp::model::TransferDirection::SyncUp,
            t!("tui.sftp_sync_upload"),
            t!("tui.sftp_sync_uploading"),
        ),
        SftpPane::Remote => (
            crate::tui::sftp::model::TransferDirection::SyncDown,
            t!("tui.sftp_sync_download"),
            t!("tui.sftp_sync_downloading"),
        ),
    };
    let job_id = state.allocate_job(direction, label.to_string(), true);
    let cmd = match pane {
        SftpPane::Local => super::SftpWorkerCmd::SyncUpload {
            job_id,
            local_dir,
            remote_dir,
            resume: true,
        },
        SftpPane::Remote => super::SftpWorkerCmd::SyncDownload {
            job_id,
            remote_dir,
            local_dir,
            resume: true,
        },
    };
    state.send_cmd(cmd);
    *status_message = Some(desc.to_string());
}
