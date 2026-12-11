use crate::config::model::{parse_config_str, ConfigFile, Node};
use crate::config::writer::{delete_node_preserving_comments, replace_node_preserving_comments};
use crate::config::{backup_config, enforce_permissions_600, ResolvedConfig};
use crate::error::AppError;
use crate::history::{default_history_path, load_recent_connections, record_connection};
use crate::probe::{resolve_probe_target, ProbeManager};
use crate::ssh::jump::ConnectedChain;
use crate::ssh::{default_known_hosts_path, parse_tunnel_rule, ConnectOptions};
use crate::tui::app_state::{
    current_unix_ts, handle_list_key_event, ListCommand, ListUiState, MouseAction, StatusToast,
    TuiMutationState,
};
use crate::tui::events::{
    connect_or_focus_node, handle_auth_prompt_key, handle_workspace_mouse_event,
    resolve_history_node, start_ssh_connect,
};
use crate::tui::filter::{build_visible_nodes_in_group, cycle_group_filter};
use crate::tui::form::NodeFormState;
use crate::tui::input::TextInput;
use crate::tui::render::{
    compute_terminal_pane_sizes, compute_workspace_layout, render_app, AppView,
    AuthPromptModalState, CommandPaletteState, IoPromptState, PaletteAction, RenderContext,
    SnippetsState, TunnelModalState, TunnelRow, SIDEBAR_WIDTH_DEFAULT_PCT, SIDEBAR_WIDTH_MAX_PCT,
    SIDEBAR_WIDTH_MIN_PCT,
};
use crate::tui::session::{
    SessionCmd, SessionManager, TabStatus, TunnelReq, TunnelReqTx, WorkspaceFocus,
};
use crate::tui::sftp::{
    handle_sftp_key, handle_sftp_mouse, spawn_sftp_worker_connect, spawn_sftp_worker_from_tab,
    PendingRemoteEdit, SftpModalState, SftpWorkerCmd,
};
use crate::tui::terminal::encode_key_event;
use crate::tui::theme::{load_theme, save_theme, ThemePalette, THEME_NAMES};
use crate::tui::tree::{
    build_tree_rows, find_group_header_row, find_row_for_node, nth_shortcut_node,
};
use crate::tui::ui_helpers::{
    copy_to_clipboard, load_sidebar_width_pct, save_sidebar_width_pct, save_terminal_log_in_dir,
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::tui::app_ui::{
    handle_command_palette_key, handle_snippets_key, handle_terminal_copy_or_scroll_key,
    insert_str_at_cursor, open_export_prompt, open_import_prompt, visible_node_at_row,
    TerminalCopyAction,
};

pub(crate) use crate::tui::app_state::ConnectResultMsg;

/// 主循环：TUI 事件驱动的主入口点。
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

    let (conn_tx, conn_rx) = std::sync::mpsc::channel::<ConnectResultMsg>();
    let (auth_tx, auth_rx) = std::sync::mpsc::channel::<crate::tui::app_state::AuthPromptRequest>();

    let mut raw_yaml = fs::read_to_string(&resolved.path)?;
    let mut cfg: ConfigFile = parse_config_str(&raw_yaml)?;
    let mut theme = load_theme(&resolved.path);
    let mut theme_cursor = theme.index();

    let mut screen = crate::tui::ui_helpers::TuiScreenGuard::enter()?;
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
    let mut active_auth: Option<crate::tui::app_state::ActiveAuthPrompt> = None;
    let mut history = load_recent_connections(&history_path, 10);
    let mut history_cursor: usize = 0;
    let mut status_message: Option<String> = None;
    let mut status_toast: Option<StatusToast> = (!resolved.notes.is_empty()).then(|| {
        StatusToast::new(
            crate::tui::render::ToastLevel::Info,
            resolved.notes.join(" | "),
        )
    });
    let mut mouse_state = crate::tui::app_state::MouseInteractionState::default();

    loop {
        if terminate_requested.load(Ordering::Relaxed) {
            return Ok(0);
        }
        session_mgr.poll_events();
        for (tab_id, node) in session_mgr.due_reconnect_tabs(std::time::Instant::now()) {
            let cctx = crate::tui::app_state::ConnectCtx {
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

        let mut statuses: HashMap<usize, crate::probe::ProbeStatus> =
            HashMap::with_capacity(cfg.nodes.len());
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
                active_auth = Some(crate::tui::app_state::ActiveAuthPrompt {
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
                            let cctx = crate::tui::app_state::ConnectCtx {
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
                            crate::tui::render::AuthPromptKind::Secret { .. }
                                | crate::tui::render::AuthPromptKind::Text { .. }
                        ) {
                            auth.modal.input.insert_str(cleaned);
                        }
                    }
                }
                AppView::ImportMenu | AppView::ExportMenu => {
                    if let Some(io_state) = io_prompt.as_mut() {
                        match io_state.mode {
                            crate::tui::render::IoInputMode::ImportBase64 => {
                                let b64 = crate::tui::app_state::sanitize_base64_paste(&pasted);
                                insert_str_at_cursor(
                                    &mut io_state.input,
                                    &mut io_state.input_cursor,
                                    &b64,
                                );
                            }
                            crate::tui::render::IoInputMode::ImportFilePath
                            | crate::tui::render::IoInputMode::ImportSshConfigPath
                            | crate::tui::render::IoInputMode::ExportFilePath
                            | crate::tui::render::IoInputMode::ExportSshConfigPath => {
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
                            st.local_cursor = 0;
                            st.remote_cursor = 0;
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
                            let payload = crate::tui::terminal::format_terminal_paste(
                                &pasted,
                                tab.screen.bracketed_paste,
                            );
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
                        let cctx = crate::tui::app_state::ConnectCtx {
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
                            let cctx = crate::tui::app_state::ConnectCtx {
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
                crate::tui::app_ui::handle_form_key(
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
                crate::tui::app_ui::handle_io_key(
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
                    if view != AppView::Snippets {
                        snippets = None;
                    }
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
                        snippets =
                            Some(crate::tui::app_ui::load_snippets_for_config(&resolved.path));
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
                        let cctx = crate::tui::app_state::ConnectCtx {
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
                                let cctx = crate::tui::app_state::ConnectCtx {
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
                    let cctx = crate::tui::app_state::ConnectCtx {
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
                    snippets = Some(crate::tui::app_ui::load_snippets_for_config(&resolved.path));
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
                                    let cctx = crate::tui::app_state::ConnectCtx {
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
                                    let cctx = crate::tui::app_state::ConnectCtx {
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
                                    let cctx = crate::tui::app_state::ConnectCtx {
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
                        let cctx = crate::tui::app_state::ConnectCtx {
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
                        let cctx = crate::tui::app_state::ConnectCtx {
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
                        let cctx = crate::tui::app_state::ConnectCtx {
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
                        let cctx = crate::tui::app_state::ConnectCtx {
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
                ListCommand::DeleteSelected => {
                    if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        let id = v.original_id;
                        mutation_state.record_delete_snapshot(raw_yaml.clone());
                        if let Ok(next_yaml) = delete_node_preserving_comments(&raw_yaml, id) {
                            if backup_config(&resolved.path).is_ok()
                                && fs::write(&resolved.path, &next_yaml).is_ok()
                            {
                                let _ = enforce_permissions_600(&resolved.path);
                                raw_yaml = next_yaml;
                                if let Ok(parsed) = parse_config_str(&raw_yaml) {
                                    cfg = parsed;
                                    probe_mgr.clear();
                                }
                                status_message =
                                    Some(format!("已删除节点: {} (u 撤销)", v.node.name));
                                list_state.selected_idx = list_state
                                    .selected_idx
                                    .min(cfg.nodes.len().saturating_sub(1));
                            } else {
                                status_message = Some("删除写入失败".to_string());
                            }
                        }
                    }
                }
                ListCommand::UndoDelete => {
                    if let Some(yaml) = mutation_state.take_undo() {
                        if let Ok(parsed) = parse_config_str(&yaml) {
                            if backup_config(&resolved.path).is_ok()
                                && fs::write(&resolved.path, &yaml).is_ok()
                            {
                                let _ = enforce_permissions_600(&resolved.path);
                                raw_yaml = yaml;
                                cfg = parsed;
                                probe_mgr.clear();
                                status_message = Some("已撤销删除".to_string());
                            }
                        }
                    } else {
                        status_message = Some("没有可撤销的操作".to_string());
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
                    }
                }
                ListCommand::OpenClone => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法添加".to_string());
                    } else if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx)
                    {
                        form = Some(NodeFormState::new_clone(&v.node));
                        view = AppView::Form;
                    }
                }
                ListCommand::OpenPreview => {
                    if let Some(_v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                        view = AppView::Preview;
                    }
                }
                ListCommand::OpenHistory => {
                    view = AppView::History;
                    history_cursor = 0;
                }
                ListCommand::OpenThemePicker => {
                    view = AppView::ThemePicker;
                    theme_cursor = theme.index();
                }
                ListCommand::OpenHelp => {
                    view = AppView::Help;
                }
                ListCommand::OpenExport => {
                    io_prompt = Some(open_export_prompt());
                    view = AppView::ExportMenu;
                }
                ListCommand::OpenImport => {
                    io_prompt = Some(open_import_prompt());
                    view = AppView::ImportMenu;
                }
            }
        }
    }
}

/// Reconnect an existing `SessionTab` in-place while preserving terminal scrollback.
#[allow(clippy::too_many_arguments)]
fn reconnect_tab_by_id(
    cctx: &crate::tui::app_state::ConnectCtx<'_>,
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
    let prompter = crate::tui::app_state::TuiPrompter {
        tx: cctx.auth_tx.clone(),
    };
    let opts = ConnectOptions::for_node(&node_clone);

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
    history: &mut Vec<crate::history::HistoryEntry>,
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
            let (cmd_tx, sftp_tx, tunnel_tx) = crate::tui::session::spawn_tab_channel_task(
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
                                .send(crate::tui::session::TunnelReq::Start { rule, reply: rtx })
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

/// 全屏运行交互式会话（窄屏）。
#[allow(clippy::too_many_arguments)]
fn launch_ssh_from_established(
    rt: &tokio::runtime::Runtime,
    screen: &mut crate::tui::ui_helpers::TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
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

fn open_sftp_workspace(
    cctx: &crate::tui::app_state::ConnectCtx<'_>,
    selected_node: Option<&Node>,
    session_mgr: &SessionManager,
    sftp_state: &mut Option<SftpModalState>,
    view: &mut AppView,
    status_message: &mut Option<String>,
) {
    let local_dir = std::env::current_dir().unwrap_or_else(|_| cctx.home.to_path_buf());
    let reusable: Option<(Node, crate::tui::session::SftpReqTx)> =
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

/// Suspend TUI, invoke `$VISUAL`/`$EDITOR`/`vi` on a downloaded temp file, then upload if modified.
#[allow(clippy::too_many_arguments)]
fn run_remote_editor_for_sftp(
    screen: &mut crate::tui::ui_helpers::TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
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

fn query_tab_tunnels(
    rt: &tokio::runtime::Runtime,
    tx: &TunnelReqTx,
) -> Vec<crate::tui::session::ActiveTunnelInfo> {
    let (rtx, rrx) = tokio::sync::oneshot::channel();
    if tx.send(TunnelReq::List { reply: rtx }).is_ok() {
        if let Ok(list) = rt.block_on(rrx) {
            return list;
        }
    }
    Vec::new()
}

/// Build the initial tunnels modal state from the active tab.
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

/// Handle key events inside the tunnel manager modal.
#[allow(clippy::too_many_arguments)]
pub fn handle_tunnels_key(
    key: KeyEvent,
    state: &mut TunnelModalState,
    view: &mut AppView,
    rt: &tokio::runtime::Runtime,
    resolved: &crate::config::ResolvedConfig,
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

/// Handle global workspace shortcuts (sidebar, split, compose, tab cycling, etc.).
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
