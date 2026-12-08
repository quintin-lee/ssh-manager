pub mod filter;
pub mod form;
pub mod input;
pub mod render;
pub mod theme;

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
use crate::import_export::{decode_config_base64, encode_config_base64};
use crate::probe::{resolve_probe_target, ProbeManager, ProbeStatus};
use crate::ssh::{connect_node, default_known_hosts_path, TtyPrompter};
use crate::tui::filter::{build_visible_nodes, SortMode};
use crate::tui::form::{FormField, NodeFormState};
use crate::tui::input::{edit_string_with_cursor, insert_str_at_cursor, TextInput};
use crate::tui::render::{render_app, AppView, IoInputMode, IoPromptState, RenderContext};
use crate::tui::theme::{load_theme, save_theme, ThemePalette, THEME_NAMES};
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    execute!(w, DisableBracketedPaste, Show, LeaveAlternateScreen)?;
    w.flush()
}

struct TuiScreenGuard {
    active: bool,
}

impl TuiScreenGuard {
    fn enter() -> Result<Self, AppError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen, EnableBracketedPaste) {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        Ok(Self { active: true })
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
            if let Err(e) = execute!(stdout, EnterAlternateScreen, EnableBracketedPaste) {
                let _ = disable_raw_mode();
                return Err(e.into());
            }
            self.active = true;
        }
        Ok(())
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

    let mut raw_yaml = fs::read_to_string(&resolved.path)?;
    let mut cfg: ConfigFile = parse_config_str(&raw_yaml)?;
    let mut theme = load_theme(&resolved.path);
    let mut theme_cursor = theme.index();

    let mut screen = TuiScreenGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;

    let mut view = AppView::List;
    let mut filter_input = TextInput::default();
    let mut selected_idx: usize = 0;
    let mut scroll_offset: usize = 0;
    let mut pending_select_id: Option<usize> = None;
    let mut delete_mode = false;
    let mut sort_mode = SortMode::Group;
    let mut mutation_state = TuiMutationState::default();
    let mut form: Option<NodeFormState> = None;
    let mut io_prompt: Option<IoPromptState> = None;
    let mut history = load_recent_connections(&history_path, 10);
    let mut history_cursor: usize = 0;
    let mut status_message: Option<String> =
        (!resolved.notes.is_empty()).then(|| resolved.notes.join(" | "));

    loop {
        if terminate_requested.load(Ordering::Relaxed) {
            return Ok(0);
        }
        let targets: Vec<_> = cfg
            .nodes
            .iter()
            .map(|n| resolve_probe_target(&cfg, n))
            .collect();
        probe_mgr.schedule_missing(targets.clone());
        probe_mgr.poll_updates();

        let mut statuses: HashMap<usize, ProbeStatus> = HashMap::with_capacity(cfg.nodes.len());
        for (idx, target) in targets.iter().enumerate() {
            statuses.insert(idx + 1, probe_mgr.status_of(&target.key));
        }

        let visible = build_visible_nodes(&cfg.nodes, filter_input.as_str(), sort_mode, &statuses);
        if let Some(target_id) = pending_select_id.take() {
            if let Some(pos) = visible.iter().position(|v| v.original_id == target_id) {
                selected_idx = pos;
            }
        }
        if visible.is_empty() {
            selected_idx = 0;
            scroll_offset = 0;
        } else {
            selected_idx = selected_idx.min(visible.len() - 1);
            let list_rows = terminal
                .size()
                .map(|s| s.height.saturating_sub(8) as usize)
                .unwrap_or(15)
                .max(1);
            if selected_idx < scroll_offset {
                scroll_offset = selected_idx;
            } else if selected_idx >= scroll_offset + list_rows {
                scroll_offset = selected_idx - list_rows + 1;
            }
        }

        let now_ts = current_unix_ts();
        let cfg_display = resolved.path.display().to_string();
        terminal.draw(|f| {
            let ctx = RenderContext {
                view,
                visible: &visible,
                selected_idx,
                scroll_offset,
                filter_key: filter_input.as_str(),
                filter_cursor: filter_input.clamped_cursor(),
                delete_mode,
                sort_mode,
                theme: &theme,
                statuses: &statuses,
                history: &history,
                history_cursor,
                now_ts,
                theme_cursor,
                form: form.as_ref(),
                io_prompt: io_prompt.as_ref(),
                status_message: status_message.as_deref(),
                total_nodes: cfg.nodes.len(),
                config_path: &cfg_display,
                cfg: &cfg,
            };
            render_app(f, &ctx);
        })?;

        let poll_timeout = if probe_mgr.has_pending() {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(500)
        };
        if !event::poll(poll_timeout)? {
            continue;
        }
        let ev = event::read()?;
        if let Event::Paste(pasted) = ev {
            status_message = None;
            let cleaned = pasted.trim_matches(&['\r', '\n'][..]);
            match view {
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
                            IoInputMode::ImportFilePath | IoInputMode::ExportFilePath => {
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
                AppView::List => {
                    delete_mode = false;
                    filter_input.insert_str(cleaned);
                    selected_idx = 0;
                }
                _ => {}
            }
            continue;
        }
        let Event::Key(key) = ev else {
            continue;
        };

        status_message = None;

        match view {
            AppView::Help => {
                view = AppView::List;
                continue;
            }
            AppView::Preview => match key.code {
                KeyCode::Enter => {
                    if let Some(v) = visible.get(selected_idx) {
                        view = AppView::List;
                        launch_ssh_from_tui(
                            &rt,
                            &mut screen,
                            &mut terminal,
                            &cfg,
                            &v.node,
                            &known_hosts_path,
                            &history_path,
                            &mut history,
                            &mut probe_mgr,
                            &mut status_message,
                        )?;
                    } else {
                        view = AppView::List;
                    }
                }
                KeyCode::Char('e' | 'E') => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法编辑".to_string());
                        view = AppView::List;
                    } else if let Some(v) = visible.get(selected_idx) {
                        form = Some(NodeFormState::from_node(v.original_id, &v.node));
                        view = AppView::Form;
                    }
                }
                KeyCode::Char('c' | 'C') => {
                    if resolved.read_only {
                        status_message = Some("只读配置无法添加".to_string());
                        view = AppView::List;
                    } else if let Some(v) = visible.get(selected_idx) {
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
                            launch_ssh_from_tui(
                                &rt,
                                &mut screen,
                                &mut terminal,
                                &cfg,
                                &target_node,
                                &known_hosts_path,
                                &history_path,
                                &mut history,
                                &mut probe_mgr,
                                &mut status_message,
                            )?;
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
                    &mut raw_yaml,
                    &mut cfg,
                    &mut probe_mgr,
                    &mut mutation_state,
                    &mut pending_select_id,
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
            AppView::List => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    filter_input.clear();
                    selected_idx = 0;
                    scroll_offset = 0;
                    delete_mode = false;
                    continue;
                }

                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('r' | 'R'))
                {
                    probe_mgr.clear();
                    status_message = Some("正在刷新节点探活状态...".to_string());
                    continue;
                }

                if !filter_input.is_empty()
                    && (matches!(
                        key.code,
                        KeyCode::Left | KeyCode::Right | KeyCode::Backspace | KeyCode::Delete
                    ) || (key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('a' | 'A' | 'e' | 'E' | 'u' | 'U'))))
                {
                    if filter_input.handle_edit_key(key) {
                        selected_idx = 0;
                        scroll_offset = 0;
                    }
                    continue;
                }

                match key.code {
                    KeyCode::F(5) => {
                        probe_mgr.clear();
                        status_message = Some("正在刷新节点探活状态...".to_string());
                    }
                    KeyCode::Up => {
                        selected_idx = selected_idx.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        if !visible.is_empty() && selected_idx + 1 < visible.len() {
                            selected_idx += 1;
                        }
                    }
                    KeyCode::PageUp => {
                        selected_idx = selected_idx.saturating_sub(10);
                    }
                    KeyCode::PageDown => {
                        if !visible.is_empty() {
                            selected_idx = (selected_idx + 10).min(visible.len() - 1);
                        }
                    }
                    KeyCode::Home => {
                        selected_idx = 0;
                        scroll_offset = 0;
                    }
                    KeyCode::End => {
                        if !visible.is_empty() {
                            selected_idx = visible.len() - 1;
                        }
                    }
                    KeyCode::Esc => {
                        if delete_mode {
                            delete_mode = false;
                            status_message = Some("已取消删除模式".to_string());
                        } else {
                            filter_input.clear();
                            selected_idx = 0;
                            scroll_offset = 0;
                        }
                    }
                    KeyCode::Backspace => {
                        filter_input.backspace();
                        selected_idx = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(v) = visible.get(selected_idx) {
                            if delete_mode {
                                if resolved.read_only {
                                    status_message = Some("只读配置无法删除".to_string());
                                } else {
                                    let _ = backup_config(&resolved.path);
                                    let prev_snapshot = raw_yaml.clone();
                                    match delete_node_preserving_comments(&raw_yaml, v.original_id)
                                    {
                                        Ok(updated) => match fs::write(&resolved.path, &updated) {
                                            Ok(()) => {
                                                let _ = enforce_permissions_600(&resolved.path);
                                                mutation_state
                                                    .record_delete_snapshot(prev_snapshot);
                                                raw_yaml = updated;
                                                cfg =
                                                    parse_config_str(&raw_yaml).unwrap_or_default();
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
                                    delete_mode = false;
                                }
                            } else {
                                launch_ssh_from_tui(
                                    &rt,
                                    &mut screen,
                                    &mut terminal,
                                    &cfg,
                                    &v.node,
                                    &known_hosts_path,
                                    &history_path,
                                    &mut history,
                                    &mut probe_mgr,
                                    &mut status_message,
                                )?;
                            }
                        }
                    }
                    KeyCode::Char(c @ '1'..='9') if filter_input.is_empty() && !delete_mode => {
                        let idx = (c as usize) - ('1' as usize);
                        if let Some(v) = visible.get(idx) {
                            launch_ssh_from_tui(
                                &rt,
                                &mut screen,
                                &mut terminal,
                                &cfg,
                                &v.node,
                                &known_hosts_path,
                                &history_path,
                                &mut history,
                                &mut probe_mgr,
                                &mut status_message,
                            )?;
                        }
                    }
                    KeyCode::Char('g') if filter_input.is_empty() => {
                        selected_idx = 0;
                    }
                    KeyCode::Char('G') if filter_input.is_empty() => {
                        if !visible.is_empty() {
                            selected_idx = visible.len() - 1;
                        }
                    }
                    KeyCode::Char('s' | 'S') if filter_input.is_empty() => {
                        pending_select_id = visible.get(selected_idx).map(|v| v.original_id);
                        sort_mode = sort_mode.next();
                        status_message = Some(format!("排序方式: 按{}", sort_mode.label()));
                    }
                    KeyCode::Char('d' | 'D') if filter_input.is_empty() => {
                        delete_mode = !delete_mode;
                    }
                    KeyCode::Char('u' | 'U') if filter_input.is_empty() => {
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
                    KeyCode::Char('a' | 'A') if filter_input.is_empty() => {
                        delete_mode = false;
                        if resolved.read_only {
                            status_message = Some("只读配置无法添加".to_string());
                        } else {
                            form = Some(NodeFormState::new_add());
                            view = AppView::Form;
                        }
                    }
                    KeyCode::Char('e' | 'E') if filter_input.is_empty() => {
                        delete_mode = false;
                        if resolved.read_only {
                            status_message = Some("只读配置无法编辑".to_string());
                        } else if let Some(v) = visible.get(selected_idx) {
                            form = Some(NodeFormState::from_node(v.original_id, &v.node));
                            view = AppView::Form;
                        }
                    }
                    KeyCode::Char('c' | 'C') if filter_input.is_empty() => {
                        delete_mode = false;
                        if resolved.read_only {
                            status_message = Some("只读配置无法克隆".to_string());
                        } else if let Some(v) = visible.get(selected_idx) {
                            form = Some(NodeFormState::new_clone(&v.node));
                            view = AppView::Form;
                        }
                    }
                    KeyCode::Char('p' | 'P') if filter_input.is_empty() => {
                        if !visible.is_empty() {
                            view = AppView::Preview;
                        }
                    }
                    KeyCode::Char('r' | 'R') if filter_input.is_empty() => {
                        history_cursor = 0;
                        view = AppView::History;
                    }
                    KeyCode::Char('t' | 'T') if filter_input.is_empty() => {
                        theme_cursor = theme.index();
                        view = AppView::ThemePicker;
                    }
                    KeyCode::Char('h' | 'H') if filter_input.is_empty() => {
                        view = AppView::Help;
                    }
                    KeyCode::Char('x' | 'X') if filter_input.is_empty() => {
                        delete_mode = false;
                        io_prompt = Some(IoPromptState {
                            title: "导出配置".to_string(),
                            prompt: "选择导出方式: 1) Base64 屏幕输出  2) 保存到文件".to_string(),
                            input: String::new(),
                            input_cursor: 0,
                            output_preview: None,
                            mode: IoInputMode::ChooseExport,
                        });
                        view = AppView::ExportMenu;
                    }
                    KeyCode::Char('i' | 'I') if filter_input.is_empty() => {
                        delete_mode = false;
                        if resolved.read_only {
                            status_message = Some("只读配置无法导入".to_string());
                        } else {
                            io_prompt = Some(IoPromptState {
                                title: "导入配置".to_string(),
                                prompt: "选择导入方式: 1) Base64 字符串  2) 从文件导入".to_string(),
                                input: String::new(),
                                input_cursor: 0,
                                output_preview: None,
                                mode: IoInputMode::ChooseImport,
                            });
                            view = AppView::ImportMenu;
                        }
                    }
                    KeyCode::Char('q' | 'Q') if filter_input.is_empty() => {
                        return Ok(0);
                    }
                    KeyCode::Char(c) if !c.is_control() => {
                        delete_mode = false;
                        filter_input.insert_char(c);
                        selected_idx = 0;
                    }
                    _ => {}
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn launch_ssh_from_tui(
    rt: &tokio::runtime::Runtime,
    screen: &mut TuiScreenGuard,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    cfg: &ConfigFile,
    node: &crate::config::model::Node,
    known_hosts_path: &std::path::Path,
    history_path: &std::path::Path,
    history: &mut Vec<HistoryEntry>,
    probe_mgr: &mut ProbeManager,
    status_message: &mut Option<String>,
) -> Result<(), AppError> {
    screen.suspend();
    println!(">>> 连接中: {} ({})...", node.name, node.host);

    let ts = current_unix_ts();
    let _ = record_connection(history_path, &node.name, &node.host, ts);
    *history = load_recent_connections(history_path, 10);

    let res = rt.block_on(connect_node(cfg, node, known_hosts_path, &TtyPrompter));
    if let Err(err) = &res {
        *status_message = Some(format!("连接失败 (退出码 {}): {err}", err.exit_code()));
    } else if let Ok(code) = res {
        if code != 0 {
            *status_message = Some(format!("会话退出码: {code}"));
        }
    }

    let probe_key = resolve_probe_target(cfg, node).key;
    probe_mgr.invalidate(&probe_key);

    screen.resume()?;
    terminal.clear()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_form_key(
    key: KeyEvent,
    form_opt: &mut Option<NodeFormState>,
    view: &mut AppView,
    resolved: &ResolvedConfig,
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

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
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

    if form.editing {
        match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                form.editing = false;
            }
            KeyCode::Tab => {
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
        return;
    }

    match key.code {
        KeyCode::Esc => {
            *form_opt = None;
            *view = AppView::List;
        }
        KeyCode::Up => {
            form.focused = if form.focused == 0 {
                FormField::ALL.len() - 1
            } else {
                form.focused - 1
            };
        }
        KeyCode::Down | KeyCode::Tab => {
            form.focused = (form.focused + 1) % FormField::ALL.len();
        }
        KeyCode::Left => {
            form.cycle_active_choice(false);
        }
        KeyCode::Right | KeyCode::Char(' ') => {
            form.cycle_active_choice(true);
        }
        KeyCode::Enter if form.active_field().is_choice() => {
            form.cycle_active_choice(true);
        }
        KeyCode::Enter => {
            form.begin_edit();
        }
        _ => {}
    }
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
        IoInputMode::ChooseExport => match key.code {
            KeyCode::Char('1') => {
                io_state.mode = IoInputMode::ShowBase64;
                io_state.prompt = "Base64 导出内容（包含明文凭据，请妥善保管）:".to_string();
                io_state.output_preview = Some(encode_config_base64(raw_yaml));
            }
            KeyCode::Char('2') => {
                io_state.mode = IoInputMode::ExportFilePath;
                io_state.prompt =
                    "请输入导出路径 (留空默认 ./ssh-manager-config.yaml):".to_string();
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            _ => {}
        },
        IoInputMode::ExportFilePath => match key.code {
            KeyCode::Esc => {
                *io_opt = None;
                *view = AppView::List;
            }
            KeyCode::Enter => {
                let raw_target = if io_state.input.trim().is_empty() {
                    "./ssh-manager-config.yaml"
                } else {
                    io_state.input.trim()
                };
                let target_path = expand_tilde(raw_target, home);
                match fs::write(&target_path, raw_yaml.as_str()) {
                    Ok(_) => {
                        let _ = enforce_permissions_600(&target_path);
                        *status_message = Some(format!("配置已导出到: {}", target_path.display()));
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
                        let _ = backup_config(&resolved.path);
                        match fs::write(&resolved.path, &yaml) {
                            Ok(()) => {
                                let _ = enforce_permissions_600(&resolved.path);
                                mutation_state.invalidate_undo();
                                *raw_yaml = yaml;
                                *cfg = new_cfg;
                                probe_mgr.clear();
                                *status_message = Some("Base64 配置导入成功".to_string());
                            }
                            Err(e) => {
                                *status_message = Some(format!("导入写入失败: {e}"));
                            }
                        }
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
                        let _ = backup_config(&resolved.path);
                        match fs::write(&resolved.path, &yaml) {
                            Ok(()) => {
                                let _ = enforce_permissions_600(&resolved.path);
                                mutation_state.invalidate_undo();
                                *raw_yaml = yaml;
                                *cfg = new_cfg;
                                probe_mgr.clear();
                                *status_message = Some(format!("配置导入成功: {}", src.display()));
                            }
                            Err(e) => {
                                *status_message = Some(format!("导入写入失败: {e}"));
                            }
                        }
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
        IoInputMode::ShowBase64 => {}
    }
}
