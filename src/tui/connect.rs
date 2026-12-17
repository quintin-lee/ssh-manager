use crate::config::model::{parse_config_str, ConfigFile, Node};
use crate::config::writer::replace_node_preserving_comments;
use crate::config::{persist_config, ResolvedConfig};
use crate::error::AppError;
use crate::history::{load_recent_connections, record_connection};
use crate::probe::ProbeManager;
use crate::ssh::jump::ConnectedChain;
use crate::ssh::{parse_tunnel_rule, ConnectOptions};
use crate::t;
use crate::tui::app_state::{ConnectCtx, ConnectResultMsg, TuiPrompter};
use crate::tui::input::TextInput;
use crate::tui::render::{AppView, TunnelModalState, TunnelRow};
use crate::tui::session::{SessionManager, TabStatus, TunnelReq, TunnelReqTx};
use crate::tui::sftp::{SftpModalState, SftpWorkerCmd};
use crate::tui::ui_helpers::TuiScreenGuard;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::fs;
use std::io;
use std::time::Duration;

fn wait_oneshot<T>(
    rt: &tokio::runtime::Runtime,
    rx: tokio::sync::oneshot::Receiver<T>,
) -> Option<T> {
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .ok()
            .and_then(|res| res.ok())
    })
}

/// Reconnect an existing `SessionTab` in-place while preserving terminal scrollback.
pub(crate) fn reconnect_tab_by_id(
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
        *status_message = Some(t!(
            "tui.reconnecting",
            "0",
            node.name,
            "1",
            node.host,
            "2",
            node.port.to_string()
        ));
    }
}

/// Attach to created tab without flicker on top of established connection.
#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_tab_from_established(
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
    let ts = crate::tui::app_state::current_unix_ts();
    let _ = record_connection(history_path, &node.name, &node.host, ts);
    *history = load_recent_connections(history_path, 10);

    let term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());
    let channel_res: Result<_, AppError> = rt.block_on(async {
        match tokio::time::timeout(Duration::from_secs(15), async {
            let ch = chain.target_handle.channel_open_session().await?;
            ch.request_pty(false, &term, cols as u32, rows as u32, 0, 0, &[])
                .await?;
            ch.request_shell(true).await?;
            Ok(ch)
        })
        .await
        {
            Ok(res) => res,
            Err(_) => Err(AppError::Message(
                t!("tui.channel_open_timeout").to_string(),
            )),
        }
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
                session_mgr.pending_output_counter(),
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
                            let (rtx, _rrx) = tokio::sync::oneshot::channel();
                            if tunnel_tx
                                .send(TunnelReq::Start { rule, reply: rtx })
                                .is_ok()
                            {
                                started_cnt += 1;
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
                    *status_message = Some(t!(
                        "tui.tab_opened_tunnels_partial",
                        "started",
                        started_cnt.to_string(),
                        "warn",
                        warn
                    ));
                } else if started_cnt > 0 {
                    *status_message = Some(t!(
                        "tui.tab_opened_tunnels",
                        "name",
                        node.name.clone(),
                        "started",
                        started_cnt.to_string()
                    ));
                } else {
                    *status_message = Some(t!("tui.tab_opened_simple", "name", node.name.clone()));
                }
            }
        }
        Err(err) => {
            session_mgr.mark_tab_error(tab_id, err.to_string());
            *status_message = Some(t!("tui.open_channel_failed", "err", err));
        }
    }
}

/// 全屏运行交互式会话（窄屏）。
pub(crate) fn launch_ssh_from_established(
    rt: &tokio::runtime::Runtime,
    screen: &mut TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    chain: ConnectedChain,
    node: &Node,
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
            *status_message = Some(t!("ui.session_ended", "name", node.name, "host", node.host));
        }
        Ok(c) => {
            *status_message = Some(t!("tui.session_exit_code", "c", c));
        }
        Err(err) => {
            *status_message = Some(t!(
                "ui.session_error",
                "code",
                err.exit_code().to_string(),
                "err",
                err.to_string()
            ));
        }
    }
    Ok(())
}

/// Open SFTP workspace (reuse existing session or create new connection).
pub(crate) fn open_sftp_workspace(
    cctx: &ConnectCtx<'_>,
    selected_node: Option<&Node>,
    session_mgr: &SessionManager,
    sftp_state: &mut Option<SftpModalState>,
    view: &mut AppView,
    status_message: &mut Option<String>,
) {
    let local_dir = std::env::current_dir().unwrap_or_else(|_| cctx.home.to_path_buf());
    let reusable: Option<(Node, crate::tui::session::SftpReqTx)> = if session_mgr.focus
        == crate::tui::session::WorkspaceFocus::Terminal
        && session_mgr.is_showing_terminal()
    {
        session_mgr.sftp_sender_for_focused()
    } else if let Some(node) = selected_node {
        session_mgr
            .sftp_sender_for_node(node)
            .map(|tx| (node.clone(), tx))
    } else {
        session_mgr.sftp_sender_for_focused()
    };

    if let Some((node, sftp_tx)) = reusable {
        *sftp_state = Some(crate::tui::sftp::spawn_sftp_worker_from_tab(
            cctx.rt, node, local_dir, sftp_tx,
        ));
        *view = AppView::Sftp;
        return;
    }

    if let Some(node) = selected_node {
        *sftp_state = Some(crate::tui::sftp::spawn_sftp_worker_connect(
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
        *status_message = Some(t!("tui.select_session_or_node"));
    }
}

/// Suspend TUI, invoke `$VISUAL`/`$EDITOR`/`vi` on a downloaded temp file, then upload if modified.
pub(crate) fn run_remote_editor_for_sftp(
    screen: &mut TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    pending: crate::tui::sftp::PendingRemoteEdit,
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
                let msg = t!("tui.syncing_remote", "remote_path", remote_path);
                sftp.status_line = Some(msg.clone());
                *status_message = Some(msg);
            }
            Ok(_) => {
                let _ = fs::remove_file(&pending.local_temp_path);
                let msg = t!("tui.file_not_modified");
                sftp.status_line = Some(msg.clone());
                *status_message = Some(msg);
            }
            Err(e) => {
                let _ = fs::remove_file(&pending.local_temp_path);
                let msg = t!("tui.read_edited_file_failed", "e", e.to_string());
                sftp.status_line = Some(msg.clone());
                *status_message = Some(msg);
            }
        },
        Ok(st) => {
            let msg = t!(
                "tui.editor_exit_abnormal",
                "status",
                st.to_string(),
                "path",
                pending.local_temp_path.display().to_string()
            );
            sftp.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
        Err(e) => {
            let _ = fs::remove_file(&pending.local_temp_path);
            let msg = t!("tui.editor_start_failed", "bin", bin, "e", e.to_string());
            sftp.status_line = Some(msg.clone());
            *status_message = Some(msg);
        }
    }
    Ok(())
}

/// 查询标签页的活跃隧道列表。
pub(crate) fn query_tab_tunnels(
    rt: &tokio::runtime::Runtime,
    tx: &TunnelReqTx,
) -> Vec<crate::tui::session::ActiveTunnelInfo> {
    let (rtx, rrx) = tokio::sync::oneshot::channel();
    if tx.send(TunnelReq::List { reply: rtx }).is_ok() {
        if let Some(list) = wait_oneshot(rt, rrx) {
            return list;
        }
    }
    Vec::new()
}

/// 从当前标签页构建隧道模态状态。
pub fn open_tunnels_modal(
    rt: &tokio::runtime::Runtime,
    cfg: &ConfigFile,
    session_mgr: &SessionManager,
    tunnel_state: &mut Option<crate::tui::render::TunnelModalState>,
    view: &mut AppView,
    status_message: &mut Option<String>,
) {
    let Some(tab) = session_mgr.focused_tab() else {
        *status_message = Some(t!("tui.need_active_session_tunnel").to_string());
        return;
    };
    if tab.status != TabStatus::Active {
        *status_message = Some(t!("tui.session_not_ready"));
        return;
    }
    let Some(tx) = tab.tunnel_req_tx.as_ref() else {
        *status_message = Some(t!("tui.tunnel_unsupported_tab"));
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
    *tunnel_state = Some(crate::tui::render::TunnelModalState::from_session(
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
                                match wait_oneshot(rt, rrx) {
                                    Some(Ok(info)) => {
                                        *status_message = Some(t!(
                                            "tui.tunnel_started_pair",
                                            "src",
                                            info.listen_display.clone(),
                                            "dst",
                                            info.target_display.clone()
                                        ));
                                    }
                                    Some(Err(e)) => {
                                        state.error = Some(e.to_string());
                                        state.adding = Some(input);
                                        return;
                                    }
                                    None => {
                                        state.error = Some(t!("tui.tunnel_op_timeout").to_string());
                                        return;
                                    }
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
                state.error = Some(t!("tui.session_disconnected"));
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
                    let _ = wait_oneshot(rt, rrx);
                }
                *status_message = Some(t!(
                    "ui.tunnel_stopped",
                    "display",
                    row.listen_display.clone()
                ));
            } else {
                let (rtx, rrx) = tokio::sync::oneshot::channel();
                if tx
                    .send(TunnelReq::Start {
                        rule: row.rule.clone(),
                        reply: rtx,
                    })
                    .is_ok()
                {
                    match wait_oneshot(rt, rrx) {
                        Some(Ok(info)) => {
                            *status_message = Some(t!(
                                "tui.tunnel_started_pair",
                                "src",
                                info.listen_display.clone(),
                                "dst",
                                info.target_display.clone()
                            ));
                        }
                        Some(Err(e)) => {
                            state.error = Some(e.to_string());
                            return;
                        }
                        None => {
                            state.error = Some(t!("tui.tunnel_op_timeout").to_string());
                            return;
                        }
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
                state.error = Some(t!("tui.readonly_no_tunnel"));
                return;
            }
            let Some(node_id) = state.original_node_id else {
                state.error = Some(t!("tui.no_writable_config"));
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
                    if let Err(e) = persist_config(resolved, &next_yaml, true) {
                        state.error = Some(t!("tui.write_config_failed", "e", e.to_string()));
                        return;
                    }
                    *raw_yaml = next_yaml;
                    if let Ok(parsed) = parse_config_str(raw_yaml) {
                        *cfg = parsed;
                    }
                    row.in_config = !row.in_config;
                    if let Some(tab) = session_mgr.tabs.iter_mut().find(|t| t.id == state.tab_id) {
                        tab.node.forwards = updated_node.forwards;
                    }
                    *status_message = Some(if row.in_config {
                        t!("ui.tunnel_saved", "display", row.listen_display.clone())
                    } else {
                        t!("ui.tunnel_removed", "display", row.listen_display.clone())
                    });
                }
                Err(e) => {
                    state.error = Some(t!("tui.update_config_failed", "e", e.to_string()));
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
                    let _ = wait_oneshot(rt, rrx);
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
                            if let Err(e) = persist_config(resolved, &next_yaml, true) {
                                state
                                    .rows
                                    .insert(state.cursor.min(state.rows.len()), row.clone());
                                state.error =
                                    Some(t!("tui.write_config_failed", "e", e.to_string()));
                                return;
                            }
                            *raw_yaml = next_yaml;
                            if let Ok(parsed) = parse_config_str(raw_yaml) {
                                *cfg = parsed;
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
            *status_message = Some(t!(
                "ui.tunnel_deleted",
                "display",
                row.listen_display.clone()
            ));
        }
        _ => {}
    }
}
