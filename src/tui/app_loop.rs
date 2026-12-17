use crate::config::model::{parse_config_str, ConfigFile};
use crate::config::writer::delete_node_preserving_comments;
use crate::config::{backup_config, enforce_permissions_600, ResolvedConfig};
use crate::error::AppError;
use crate::history::{default_history_path, load_recent_connections, record_connection};
use crate::probe::{resolve_probe_target, ProbeManager};
use crate::ssh::default_known_hosts_path;
use crate::t;
use crate::tui::app_state::{
    current_unix_ts, handle_list_key_event, ListCommand, ListUiState, MouseAction, StatusToast,
    TuiMutationState,
};
use crate::tui::connect::{
    attach_tab_from_established, launch_ssh_from_established, open_sftp_workspace,
    open_tunnels_modal, reconnect_tab_by_id, run_remote_editor_for_sftp,
};
use crate::tui::events::{
    connect_or_focus_node, handle_auth_prompt_key, handle_workspace_mouse_event,
    resolve_history_node, start_ssh_connect,
};
use crate::tui::filter::{build_visible_nodes_in_group, cycle_group_filter};
use crate::tui::form::NodeFormState;
use crate::tui::input::TextInput;
use crate::tui::render::model::{ConfigMenuItem, ConfigMenuState};
use crate::tui::render::{
    compute_terminal_pane_sizes, compute_workspace_layout, render_app, AppView,
    AuthPromptModalState, CommandPaletteState, IoPromptState, PaletteAction, RenderContext,
    SnippetsState, TunnelModalState, SIDEBAR_WIDTH_DEFAULT_PCT,
};
use crate::tui::session::{SessionCmd, SessionManager, TabStatus, WorkspaceFocus};
use crate::tui::sftp::{handle_sftp_key, handle_sftp_mouse, SftpModalState};
use crate::tui::terminal::encode_key_event;
use crate::tui::theme::{load_theme, save_theme, ThemePalette, THEME_NAMES};
use crate::tui::tree::{
    build_tree_rows, find_group_header_row, find_row_for_node, nth_shortcut_node,
};
use crate::tui::ui_helpers::{
    copy_to_clipboard, load_sidebar_width_pct, save_sidebar_width_pct, save_terminal_log_in_dir,
};
use crate::tui::workspace::{
    handle_workspace_global_key, workspace_resize_sidebar, workspace_swap_panes,
    workspace_toggle_compose, workspace_toggle_mouse, workspace_toggle_sidebar,
    workspace_toggle_split,
};
use crossterm::event::{self, Event, KeyCode, KeyModifiers};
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

/// Construct `ConnectCtx` (repeated 8 times in main loop, now converged).
fn connect_ctx<'a>(
    rt: &'a tokio::runtime::Runtime,
    conn_tx: &'a std::sync::mpsc::Sender<crate::tui::app_state::ConnectResultMsg>,
    auth_tx: &'a std::sync::mpsc::Sender<crate::tui::app_state::AuthPromptRequest>,
    cfg: &'a ConfigFile,
    known_hosts_path: &'a std::path::Path,
    home: &'a std::path::Path,
) -> crate::tui::app_state::ConnectCtx<'a> {
    crate::tui::app_state::ConnectCtx {
        rt,
        conn_tx,
        auth_tx,
        cfg,
        known_hosts_path,
        home,
    }
}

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
    let mut config_menu_state: Option<ConfigMenuState> = None;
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
            let cctx = connect_ctx(&rt, &conn_tx, &auth_tx, &cfg, &known_hosts_path, &home);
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
                config_menu: config_menu_state.as_ref(),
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
                        // 清除全屏"连接中"覆盖层（宽屏标签页模式下也设置了 connecting）
                        if list_state
                            .connecting
                            .as_ref()
                            .is_some_and(|c| c.node.name == msg.node.name)
                        {
                            list_state.connecting = None;
                        }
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
                        if list_state
                            .connecting
                            .as_ref()
                            .is_some_and(|c| c.node.name == msg.node.name)
                        {
                            list_state.connecting = None;
                        }
                        if session_mgr.mark_tab_error(tab_id, err.to_string()) {
                            status_message = Some(t!(
                                "tui.connect_failed_node",
                                "name",
                                msg.node.name,
                                "err",
                                err
                            ));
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
                        status_message = Some(t!("tui.connect_failed", "err", err));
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
                        status_message = Some(t!(
                            "tui.copied_chars",
                            "count",
                            text.chars().count().to_string()
                        ));
                    }
                    MouseAction::ConnectSelected => {
                        if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx) {
                            let cctx = connect_ctx(
                                &rt,
                                &conn_tx,
                                &auth_tx,
                                &cfg,
                                &known_hosts_path,
                                &home,
                            );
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
                    status_message = Some(t!("tui.ssh_auth_submitted").to_string());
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
                    status_message = Some(t!("tui.connection_cancelled"));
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
                        let cctx =
                            connect_ctx(&rt, &conn_tx, &auth_tx, &cfg, &known_hosts_path, &home);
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
                        status_message = Some(t!("tui.readonly_no_edit"));
                        view = AppView::List;
                    } else if let Some(v) = visible_node_at_row(&tree_rows, list_state.selected_idx)
                    {
                        form = Some(NodeFormState::from_node(v.original_id, &v.node));
                        view = AppView::Form;
                    }
                }
                KeyCode::Char('c' | 'C') => {
                    if resolved.read_only {
                        status_message = Some(t!("tui.readonly_no_add"));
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
                            let cctx = connect_ctx(
                                &rt,
                                &conn_tx,
                                &auth_tx,
                                &cfg,
                                &known_hosts_path,
                                &home,
                            );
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
                            status_message = Some(t!(
                                "tui.history_node_gone",
                                "name",
                                entry.name,
                                "host",
                                entry.host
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
                            status_message = Some(format!(
                                "Theme switched to: {} (read-only mode not persisted)",
                                theme.label
                            ));
                        } else {
                            status_message = Some(format!("Theme switched to: {}", theme.label));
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
                    crate::tui::connect::handle_tunnels_key(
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
                        let cctx =
                            connect_ctx(&rt, &conn_tx, &auth_tx, &cfg, &known_hosts_path, &home);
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
                        status_message = Some(t!(
                            "tui.sidebar_reset",
                            "pct",
                            SIDEBAR_WIDTH_DEFAULT_PCT.to_string()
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
                                status_message = Some(t!("tui.copy_mode_entered").to_string());
                            }
                        } else {
                            status_message = Some(t!("tui.need_session_tab"));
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
                                        Some(format!("Terminal log saved: {}", path.display()));
                                }
                                Err(e) => {
                                    status_message =
                                        Some(t!("tui.save_log_failed", "e", e.to_string()));
                                }
                            }
                        } else {
                            status_message = Some(t!("tui.need_session_tab"));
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
                                    Some(t!("tui.connecting_cancel", "name", node.name));
                            } else {
                                if is_active {
                                    let _ = tab.cmd_tx.send(SessionCmd::Close);
                                }
                                let cctx = connect_ctx(
                                    &rt,
                                    &conn_tx,
                                    &auth_tx,
                                    &cfg,
                                    &known_hosts_path,
                                    &home,
                                );
                                reconnect_tab_by_id(
                                    &cctx,
                                    tab_id,
                                    &node,
                                    &mut session_mgr,
                                    &mut status_message,
                                );
                            }
                        } else {
                            status_message = Some(t!("tui.no_session_selected"));
                        }
                        None
                    }
                    PaletteAction::ToggleAutoReconnect => {
                        if let Some((name, enabled)) = session_mgr.toggle_focused_auto_reconnect() {
                            status_message = Some(t!(
                                "tui.auto_reconnect_toggle",
                                "state",
                                if enabled {
                                    t!("tui.enabled")
                                } else {
                                    t!("tui.disabled")
                                },
                                "name",
                                name
                            ));
                        } else {
                            status_message = Some(t!("tui.need_session_tab"));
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
                // Skip global shortcuts when user is typing in search/filter input
                if list_state.searching {
                    let (_cmd, msg) = handle_list_key_event(&mut list_state, key, &tree_rows);
                    if msg.is_some() {
                        status_message = msg;
                    }
                    // Commands from searching mode are typically None or just navigation
                    // which are handled directly by handle_list_key_event
                    continue;
                }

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
                    let cctx = connect_ctx(&rt, &conn_tx, &auth_tx, &cfg, &known_hosts_path, &home);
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
                if let Some(shortcut) =
                    crate::tui::app_state::list_view_plain_shortcut(key, &list_state, &session_mgr)
                {
                    match shortcut {
                        crate::tui::app_state::ListPlainShortcut::FocusExistingTab => {
                            if let Some(v) =
                                visible_node_at_row(&tree_rows, list_state.selected_idx)
                            {
                                if let Some(tab_idx) = session_mgr.find_active_tab_for_node(&v.node)
                                {
                                    session_mgr.select_tab(tab_idx);
                                    status_message = Some(t!(
                                        "tui.focus_existing_tab",
                                        "idx",
                                        (tab_idx + 1).to_string()
                                    ));
                                } else {
                                    status_message = Some(t!(
                                        "tui.connect_new_tab",
                                        "name",
                                        v.node.name.clone()
                                    ));
                                }
                            }
                        }
                        crate::tui::app_state::ListPlainShortcut::OpenConfigMenu => {
                            let theme_name = THEME_NAMES[theme.index()];
                            config_menu_state = Some(ConfigMenuState::new(
                                &cfg,
                                theme_name,
                                list_state.sidebar_width_pct,
                            ));
                            view = AppView::ConfigMenu;
                        }
                    }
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
                                status_message =
                                    Some(format!("Broadcast command to {sent} active sessions"));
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
                                    status_message = Some(t!(
                                        "tui.copied_chars",
                                        "count",
                                        text.chars().count().to_string()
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
                                            status_message = Some(format!(
                                                "Terminal log saved: {}",
                                                path.display()
                                            ));
                                        }
                                        Err(e) => {
                                            status_message =
                                                Some(t!("tui.save_log_failed", "e", e.to_string()));
                                        }
                                    }
                                }
                                TerminalCopyAction::Exited => {
                                    status_message = Some(t!("tui.copy_mode_exited").to_string());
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
                                        Some(t!("tui.connecting_cancel", "name", node.name));
                                }
                                TabStatus::Active => {
                                    let _ = tab.cmd_tx.send(SessionCmd::Close);
                                    let cctx = connect_ctx(
                                        &rt,
                                        &conn_tx,
                                        &auth_tx,
                                        &cfg,
                                        &known_hosts_path,
                                        &home,
                                    );
                                    reconnect_tab_by_id(
                                        &cctx,
                                        tab_id,
                                        &node,
                                        &mut session_mgr,
                                        &mut status_message,
                                    );
                                }
                                TabStatus::Exited(_) | TabStatus::Error(_) => {
                                    let cctx = connect_ctx(
                                        &rt,
                                        &conn_tx,
                                        &auth_tx,
                                        &cfg,
                                        &known_hosts_path,
                                        &home,
                                    );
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
                                    status_message =
                                        Some(format!("Cancelled reconnect: {}", node.name));
                                } else if let Some(closed) = session_mgr.close_focused_tab() {
                                    status_message =
                                        Some(format!("Cancelled connection: {closed}"));
                                }
                            }
                        }
                        Some((tab_id, node, TabStatus::Exited(_) | TabStatus::Error(_), _)) => {
                            match key.code {
                                KeyCode::Enter | KeyCode::Char('r' | 'R') => {
                                    let cctx = connect_ctx(
                                        &rt,
                                        &conn_tx,
                                        &auth_tx,
                                        &cfg,
                                        &known_hosts_path,
                                        &home,
                                    );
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
                                        status_message = Some(format!("Closed tab: {closed}"));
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
            AppView::ConfigMenu => {
                if let Some(state) = config_menu_state.as_mut() {
                    let should_exit = handle_config_menu_key(
                        key.code,
                        state,
                        &cfg,
                        &resolved,
                        &mut status_message,
                    );
                    if should_exit {
                        view = AppView::List;
                        config_menu_state = None;
                    }
                } else {
                    view = AppView::List;
                }
                continue;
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
                        Some(g) => t!("tui.filter_group", "g", g),
                        None => t!("tui.show_all_groups"),
                    });
                }
                ListCommand::ConnectSelected
                | ListCommand::ConnectNewTabSelected
                | ListCommand::ConnectNativeSelected
                | ListCommand::ConnectIndex(_) => {
                    dispatch_connect_cmd(
                        cmd,
                        &rt,
                        &conn_tx,
                        &auth_tx,
                        &cfg,
                        &known_hosts_path,
                        &home,
                        &tree_rows,
                        &term_area,
                        &mut list_state,
                        &mut session_mgr,
                        &mut status_message,
                    );
                }
                ListCommand::DeleteSelected | ListCommand::UndoDelete => {
                    dispatch_mutation_cmd(
                        cmd,
                        &resolved,
                        &tree_rows,
                        &mut list_state,
                        &mut raw_yaml,
                        &mut cfg,
                        &mut probe_mgr,
                        &mut mutation_state,
                        &mut status_message,
                    );
                }
                ListCommand::OpenAdd
                | ListCommand::OpenEdit
                | ListCommand::OpenClone
                | ListCommand::OpenPreview
                | ListCommand::OpenHistory
                | ListCommand::OpenThemePicker
                | ListCommand::OpenHelp
                | ListCommand::OpenExport
                | ListCommand::OpenImport => {
                    dispatch_modal_cmd(
                        cmd,
                        &resolved,
                        &tree_rows,
                        &mut list_state,
                        &mut form,
                        &mut view,
                        &mut history_cursor,
                        &mut theme_cursor,
                        &theme,
                        &mut io_prompt,
                        &mut status_message,
                    );
                }
            }
        }
    }
}

/// 节点连接命令分发:ConnectSelected / ConnectNewTabSelected / ConnectNativeSelected / ConnectIndex。
#[allow(clippy::too_many_arguments)]
fn dispatch_connect_cmd(
    cmd: ListCommand,
    rt: &tokio::runtime::Runtime,
    conn_tx: &std::sync::mpsc::Sender<crate::tui::app_state::ConnectResultMsg>,
    auth_tx: &std::sync::mpsc::Sender<crate::tui::app_state::AuthPromptRequest>,
    cfg: &ConfigFile,
    known_hosts_path: &std::path::Path,
    home: &std::path::Path,
    tree_rows: &[crate::tui::tree::TreeRow],
    term_area: &Rect,
    list_state: &mut ListUiState,
    session_mgr: &mut SessionManager,
    status_message: &mut Option<String>,
) {
    let cctx = connect_ctx(rt, conn_tx, auth_tx, cfg, known_hosts_path, home);
    match cmd {
        ListCommand::ConnectSelected => {
            if let Some(v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                connect_or_focus_node(
                    &cctx,
                    &v.node,
                    *term_area,
                    false,
                    false,
                    list_state,
                    session_mgr,
                    status_message,
                );
            }
        }
        ListCommand::ConnectNewTabSelected => {
            if let Some(v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                connect_or_focus_node(
                    &cctx,
                    &v.node,
                    *term_area,
                    false,
                    true,
                    list_state,
                    session_mgr,
                    status_message,
                );
            }
        }
        ListCommand::ConnectNativeSelected => {
            if let Some(v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                connect_or_focus_node(
                    &cctx,
                    &v.node,
                    *term_area,
                    true,
                    true,
                    list_state,
                    session_mgr,
                    status_message,
                );
            }
        }
        ListCommand::ConnectIndex(idx) => {
            if let Some(v) = nth_shortcut_node(tree_rows, idx) {
                connect_or_focus_node(
                    &cctx,
                    &v.node,
                    *term_area,
                    false,
                    true,
                    list_state,
                    session_mgr,
                    status_message,
                );
            }
        }
        _ => unreachable!("dispatch_connect_cmd only handles Connect* variants"),
    }
}

/// 节点增删改命令分发:DeleteSelected / UndoDelete。
#[allow(clippy::too_many_arguments)]
fn dispatch_mutation_cmd(
    cmd: ListCommand,
    resolved: &ResolvedConfig,
    tree_rows: &[crate::tui::tree::TreeRow],
    list_state: &mut ListUiState,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    probe_mgr: &mut ProbeManager,
    mutation_state: &mut TuiMutationState,
    status_message: &mut Option<String>,
) {
    match cmd {
        ListCommand::DeleteSelected => {
            if resolved.read_only {
                *status_message = Some(t!("tui.readonly_no_save").to_string());
                return;
            }
            if let Some(v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                let id = v.original_id;
                mutation_state.record_delete_snapshot(raw_yaml.clone());
                if let Ok(next_yaml) = delete_node_preserving_comments(&raw_yaml.clone(), id) {
                    if backup_config(&resolved.path).is_ok()
                        && fs::write(&resolved.path, &next_yaml).is_ok()
                    {
                        let _ = enforce_permissions_600(&resolved.path);
                        *raw_yaml = next_yaml;
                        if let Ok(parsed) = parse_config_str(raw_yaml) {
                            *cfg = parsed;
                            probe_mgr.clear();
                        }
                        *status_message =
                            Some(format!("Deleted node: {} (u to undo)", v.node.name));
                        list_state.selected_idx = list_state
                            .selected_idx
                            .min(cfg.nodes.len().saturating_sub(1));
                    } else {
                        *status_message = Some(t!("tui.delete_write_failed"));
                    }
                }
            }
        }
        ListCommand::UndoDelete => {
            if resolved.read_only {
                *status_message = Some(t!("tui.readonly_no_save").to_string());
                return;
            }
            if let Some(yaml) = mutation_state.take_undo() {
                if let Ok(parsed) = parse_config_str(&yaml) {
                    if backup_config(&resolved.path).is_ok()
                        && fs::write(&resolved.path, &yaml).is_ok()
                    {
                        let _ = enforce_permissions_600(&resolved.path);
                        *raw_yaml = yaml;
                        *cfg = parsed;
                        probe_mgr.clear();
                        *status_message = Some(t!("tui.deletion_undone"));
                        return;
                    }
                }
                mutation_state.record_delete_snapshot(yaml);
                *status_message = Some(t!("tui.delete_write_failed"));
            } else {
                *status_message = Some(t!("tui.no_undo"));
            }
        }
        _ => unreachable!("dispatch_mutation_cmd only handles Delete/Undo"),
    }
}

/// 模态打开命令分发:OpenAdd / OpenEdit / OpenClone / OpenPreview / OpenHistory /
/// OpenThemePicker / OpenHelp / OpenExport / OpenImport。
#[allow(clippy::too_many_arguments)]
fn dispatch_modal_cmd(
    cmd: ListCommand,
    resolved: &ResolvedConfig,
    tree_rows: &[crate::tui::tree::TreeRow],
    list_state: &mut ListUiState,
    form: &mut Option<NodeFormState>,
    view: &mut AppView,
    history_cursor: &mut usize,
    theme_cursor: &mut usize,
    theme: &ThemePalette,
    io_prompt: &mut Option<IoPromptState>,
    status_message: &mut Option<String>,
) {
    match cmd {
        ListCommand::OpenAdd => {
            if resolved.read_only {
                *status_message = Some(t!("tui.readonly_no_add"));
            } else {
                *form = Some(NodeFormState::new_add());
                *view = AppView::Form;
            }
        }
        ListCommand::OpenEdit => {
            if resolved.read_only {
                *status_message = Some(t!("tui.readonly_no_edit"));
            } else if let Some(v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                *form = Some(NodeFormState::from_node(v.original_id, &v.node));
                *view = AppView::Form;
            }
        }
        ListCommand::OpenClone => {
            if resolved.read_only {
                *status_message = Some(t!("tui.readonly_no_add"));
            } else if let Some(v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                *form = Some(NodeFormState::new_clone(&v.node));
                *view = AppView::Form;
            }
        }
        ListCommand::OpenPreview => {
            if let Some(_v) = visible_node_at_row(tree_rows, list_state.selected_idx) {
                *view = AppView::Preview;
            }
        }
        ListCommand::OpenHistory => {
            *view = AppView::History;
            *history_cursor = 0;
        }
        ListCommand::OpenThemePicker => {
            *view = AppView::ThemePicker;
            *theme_cursor = theme.index();
        }
        ListCommand::OpenHelp => {
            *view = AppView::Help;
        }
        ListCommand::OpenExport => {
            *io_prompt = Some(open_export_prompt());
            *view = AppView::ExportMenu;
        }
        ListCommand::OpenImport => {
            *io_prompt = Some(open_import_prompt());
            *view = AppView::ImportMenu;
        }
        _ => unreachable!("dispatch_modal_cmd only handles Open* variants"),
    }
}

/// 处理配置菜单按键。返回 true 表示应该退出配置菜单。
fn handle_config_menu_key(
    key: KeyCode,
    state: &mut ConfigMenuState,
    cfg: &ConfigFile,
    resolved: &ResolvedConfig,
    status_message: &mut Option<String>,
) -> bool {
    if state.editing {
        handle_config_edit_key(key, state, status_message);
        return false;
    }

    match key {
        KeyCode::Esc => {
            // 退出配置菜单，回到列表
            true
        }
        KeyCode::Char('q' | 'Q') => true,
        KeyCode::Up | KeyCode::Char('k' | 'K') => {
            if state.cursor > 0 {
                state.cursor -= 1;
            }
            false
        }
        KeyCode::Down | KeyCode::Char('j' | 'J') => {
            if state.cursor < state.items.len() - 1 {
                state.cursor += 1;
            }
            false
        }
        KeyCode::Enter => {
            match state.items[state.cursor] {
                ConfigMenuItem::Save => {
                    if let Err(e) = save_config_menu(cfg, resolved, state, status_message) {
                        *status_message = Some(t!("ui.config_save_failed", "e", e.to_string()));
                    } else {
                        *status_message = Some(t!("ui.config_saved").to_string());
                    }
                    // 保存后退出配置菜单
                    state.cursor = 0; // 重置，避免下次打开时选中 Save
                    true
                }
                ConfigMenuItem::Cancel => true,
                ConfigMenuItem::Lang | ConfigMenuItem::Theme | ConfigMenuItem::ProbeMode => {
                    state.editing = true;
                    state.input_text = match state.items[state.cursor] {
                        ConfigMenuItem::Lang => if state.lang_index == 0 {
                            "zh-CN"
                        } else {
                            "en-US"
                        }
                        .to_string(),
                        ConfigMenuItem::Theme => match state.theme_index {
                            0 => "dark",
                            1 => "light",
                            2 => "ocean",
                            3 => "sunset",
                            _ => "dark",
                        }
                        .to_string(),
                        ConfigMenuItem::ProbeMode => match state.probe_index {
                            0 => "tcp",
                            1 => "icmp",
                            _ => "none",
                        }
                        .to_string(),
                        _ => String::new(),
                    };
                    false
                }
                ConfigMenuItem::SidebarWidth => {
                    state.editing = true;
                    state.input_text = state.sidebar_width.to_string();
                    false
                }
            }
        }
        KeyCode::Left | KeyCode::Char('h' | 'H') => {
            match state.items[state.cursor] {
                ConfigMenuItem::Lang => {
                    state.lang_index = if state.lang_index > 0 { 0 } else { 1 };
                }
                ConfigMenuItem::Theme => {
                    state.theme_index = if state.theme_index > 0 {
                        state.theme_index - 1
                    } else {
                        3
                    };
                }
                ConfigMenuItem::ProbeMode => {
                    state.probe_index = if state.probe_index > 0 {
                        state.probe_index - 1
                    } else {
                        2
                    };
                }
                ConfigMenuItem::SidebarWidth => {
                    state.sidebar_width = state.sidebar_width.saturating_sub(5);
                }
                _ => {}
            }
            false
        }
        KeyCode::Right | KeyCode::Char('l' | 'L') => {
            match state.items[state.cursor] {
                ConfigMenuItem::Lang => {
                    state.lang_index = if state.lang_index < 1 { 1 } else { 0 };
                }
                ConfigMenuItem::Theme => {
                    state.theme_index = if state.theme_index < 3 {
                        state.theme_index + 1
                    } else {
                        0
                    };
                }
                ConfigMenuItem::ProbeMode => {
                    state.probe_index = if state.probe_index < 2 {
                        state.probe_index + 1
                    } else {
                        0
                    };
                }
                ConfigMenuItem::SidebarWidth => {
                    state.sidebar_width = state.sidebar_width.saturating_add(5).min(90);
                }
                _ => {}
            }
            false
        }
        _ => false,
    }
}

/// 处理配置菜单编辑模式按键。
fn handle_config_edit_key(
    key: KeyCode,
    state: &mut ConfigMenuState,
    _status_message: &mut Option<String>,
) {
    match key {
        KeyCode::Esc => {
            state.editing = false;
            state.input_text.clear();
        }
        KeyCode::Enter => {
            state.editing = false;
            state.input_text.clear();
        }
        KeyCode::Backspace => {
            state.input_text.pop();
        }
        KeyCode::Delete => {
            state.input_text.pop();
        }
        KeyCode::Left | KeyCode::Char('h' | 'H') => {
            state.editing = false;
        }
        KeyCode::Right | KeyCode::Char('l' | 'L') => {
            state.editing = false;
        }
        KeyCode::Char(c) => {
            // 只允许数字（sidebar width）或字母（lang/theme/probe）
            if matches!(state.items[state.cursor], ConfigMenuItem::SidebarWidth) {
                if c.is_ascii_digit() {
                    state.input_text.push(c);
                }
            } else {
                state.input_text.push(c);
            }
        }
        _ => {}
    }
}

/// 保存配置菜单的更改到配置文件。
fn save_config_menu(
    cfg: &ConfigFile,
    resolved: &ResolvedConfig,
    state: &ConfigMenuState,
    _status_message: &mut Option<String>,
) -> Result<(), AppError> {
    if resolved.read_only {
        return Err(AppError::Message(t!("config.readonly_no_save").to_string()));
    }

    let mut new_cfg = cfg.clone();

    // 更新 lang
    new_cfg.lang = if state.lang_index == 1 {
        Some("zh-CN".to_string())
    } else {
        Some("en-US".to_string())
    };

    // 更新 theme
    let theme_name = match state.theme_index {
        0 => "dark",
        1 => "light",
        2 => "ocean",
        3 => "sunset",
        _ => "dark",
    };
    let _ = save_theme(&resolved.path, theme_name);

    // 更新 sidebar width（这里只记录，实际保存由 sidebar 逻辑处理）
    // sidebar_width_pct 已经在 list_state 中，这里不直接修改 cfg

    // 序列化为 YAML
    let yaml = serde_yaml::to_string(&new_cfg)
        .map_err(|e| AppError::Message(format!("serde_yaml error: {e}")))?;

    // 写入文件
    use std::fs;
    if let Some(parent) = resolved.path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    fs::write(&resolved.path, &yaml)?;
    enforce_permissions_600(&resolved.path)?;

    // 重新初始化 i18n 以应用新语言
    if let Some(ref lang) = new_cfg.lang {
        let _ = crate::i18n::I18n::init(lang);
    }

    Ok(())
}
