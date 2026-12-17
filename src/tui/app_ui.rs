use crate::config::model::{parse_config_str, ConfigFile};
use crate::config::secret::expand_tilde;
use crate::config::writer::append_node_preserving_comments;
use crate::config::{backup_config, enforce_permissions_600};
use crate::error::AppError;
use crate::import_export::{
    decode_config_base64, encode_config_base64, export_ssh_config_str, import_ssh_config_from_path,
    redact_config_passwords_str,
};
use crate::probe::ProbeManager;
use crate::t;
use crate::tui::filter::VisibleNode;
use crate::tui::form::FormField;
use crate::tui::form::NodeFormState;
use crate::tui::input::{edit_string_with_cursor, TextInput};
use crate::tui::render::{
    AppView, CommandPaletteState, CommandSnippet, IoInputMode, IoPromptState, PaletteAction,
    SnippetAddDraft, SnippetsState,
};
use crate::tui::session::{SessionManager, WorkspaceFocus};
use crate::tui::terminal::TermScreen;
use crate::tui::tree::TreeRow;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashSet;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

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

/// Handle editing/navigation keys on `NodeFormState`.
pub fn handle_form_input_key(
    key: KeyEvent,
    form: &mut NodeFormState,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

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
        KeyCode::Char(_) if !ctrl && !form.active_field().is_choice() => {
            // Allow Alt+character for international input (e.g. macOS Option key)
            form.begin_edit();
            let idx = form.focused;
            let mut cursor = form.cursor;
            if edit_string_with_cursor(&mut form.values[idx], &mut cursor, key) {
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
pub fn handle_form_key(
    key: KeyEvent,
    form_opt: &mut Option<NodeFormState>,
    view: &mut AppView,
    resolved: &crate::config::ResolvedConfig,
    home: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    probe_mgr: &mut ProbeManager,
    _mutation_state: &mut crate::tui::app_state::TuiMutationState,
    _pending_select_id: &mut Option<usize>,
    status_message: &mut Option<String>,
) {
    if let Some(form) = form_opt.as_mut() {
        match key.code {
            KeyCode::Esc => {
                *form_opt = None;
                *view = AppView::List;
            }
            KeyCode::Enter => {
                match form.to_node() {
                    Ok(node) => {
                        if resolved.read_only {
                            *status_message = Some(t!("tui.readonly_save"));
                        } else {
                            // 保存或新建节点到配置
                            let new_yaml = if let Some(id) = form.edit_id {
                                match crate::config::writer::replace_node_preserving_comments(
                                    raw_yaml, id, &node,
                                ) {
                                    Ok(y) => y,
                                    Err(e) => {
                                        form.error = Some(e.to_string());
                                        return;
                                    }
                                }
                            } else {
                                crate::config::writer::append_node_preserving_comments(
                                    raw_yaml, &node,
                                )
                            };
                            if backup_config(&resolved.path).is_ok()
                                && fs::write(&resolved.path, &new_yaml).is_ok()
                            {
                                let _ = enforce_permissions_600(&resolved.path);
                                *raw_yaml = new_yaml;
                                if let Ok(parsed) = parse_config_str(raw_yaml) {
                                    *cfg = parsed;
                                    probe_mgr.clear();
                                }
                                *form_opt = None;
                                *view = AppView::List;
                                *status_message = Some(t!("ui.node_saved"));
                            } else {
                                *status_message = Some(t!("tui.save_write_failed"));
                            }
                        }
                    }
                    Err(e) => {
                        form.error = Some(e.to_string());
                    }
                }
            }
            _ => {
                let _ = handle_form_input_key(key, form, cfg, home);
            }
        }
    } else {
        *view = AppView::List;
    }
}

/// Build the initial export menu modal state.
pub fn open_export_prompt() -> IoPromptState {
    IoPromptState {
        title: t!("tui.export_title"),
        prompt: t!("tui.export_prompt"),
        input: String::new(),
        input_cursor: 0,
        output_preview: None,
        mode: IoInputMode::ChooseExport,
    }
}

/// Handle key input while an export modal is active.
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
                io_state.prompt = t!("tui.export_base64_prompt");
                io_state.output_preview = Some(encode_config_base64(raw_yaml));
            }
            KeyCode::Char('2') => {
                io_state.mode = IoInputMode::ShowBase64;
                io_state.prompt = t!("ui.export_base64_masked");
                let redacted = redact_config_passwords_str(cfg);
                io_state.output_preview = Some(encode_config_base64(&redacted));
            }
            KeyCode::Char('3') => {
                io_state.mode = IoInputMode::ExportFilePath;
                io_state.prompt = t!("tui.export_yaml_prompt");
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Char('4') => {
                io_state.mode = IoInputMode::ExportSshConfigPath;
                io_state.prompt = t!("tui.export_ssh_config_prompt");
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
                        *status_message = Some(format!("Exported to: {}", target_path.display()));
                    }
                    Err(e) => {
                        *status_message = Some(t!("tui.export_failed", "e", e.to_string()));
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
        title: t!("tui.import_title"),
        prompt: t!("tui.import_prompt"),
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
            *status_message = Some(t!("tui.import_write_failed", "e", e.to_string()));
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
        return Err(AppError::Message(t!(
            "tui.ssh_config_not_found",
            "path",
            src.display().to_string()
        )));
    }
    let (imported, skipped) = import_ssh_config_from_path(src, cfg, home)?;
    if imported.is_empty() {
        let msg = if skipped > 0 {
            format!("All {skipped} hosts already exist, no duplicates imported")
        } else {
            t!("tui.no_importable_hosts", "0", src.display().to_string())
        };
        return Ok((msg, false));
    }

    let mut updated = raw_yaml.clone();
    for node in &imported {
        updated = append_node_preserving_comments(&updated, node);
    }
    let new_cfg = crate::config::model::parse_config_str(&updated)?;
    let _ = backup_config(config_path);
    fs::write(config_path, &updated)?;
    let _ = enforce_permissions_600(config_path);
    *raw_yaml = updated;
    *cfg = new_cfg;

    let skipped_note = if skipped > 0 {
        t!("tui.skipped_duplicates", "skipped", skipped.to_string())
    } else {
        String::new()
    };
    Ok((
        t!(
            "tui.imported_hosts",
            "src",
            src.display().to_string(),
            "count",
            imported.len().to_string(),
            "skipped_note",
            skipped_note
        ),
        true,
    ))
}

#[allow(clippy::too_many_arguments)]
/// Handle key input while an import modal is active.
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
                io_state.prompt = t!("tui.import_base64_prompt");
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Char('2') => {
                io_state.mode = IoInputMode::ImportFilePath;
                io_state.prompt = t!("tui.import_yaml_prompt");
                io_state.input.clear();
                io_state.input_cursor = 0;
            }
            KeyCode::Char('3') => {
                io_state.mode = IoInputMode::ImportSshConfigPath;
                io_state.prompt = t!("tui.import_ssh_config_prompt");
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
                match decode_config_base64(&io_state.input).and_then(|yaml| {
                    crate::config::model::validate_config_str(&yaml).map(|c| (yaml, c))
                }) {
                    Ok((yaml, new_cfg)) => {
                        modified = persist_imported_yaml(
                            yaml,
                            new_cfg,
                            config_path,
                            raw_yaml,
                            cfg,
                            t!("tui.import_base64_success"),
                            status_message,
                        );
                    }
                    Err(e) => {
                        *status_message = Some(t!("tui.import_failed", "e", e.to_string()));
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
                    .and_then(|yaml| {
                        crate::config::model::validate_config_str(&yaml).map(|c| (yaml, c))
                    }) {
                    Ok((yaml, new_cfg)) => {
                        modified = persist_imported_yaml(
                            yaml,
                            new_cfg,
                            config_path,
                            raw_yaml,
                            cfg,
                            t!("tui.import_success", "0", src.display().to_string()),
                            status_message,
                        );
                    }
                    Err(e) => {
                        *status_message = Some(t!("tui.import_failed", "e", e.to_string()));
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
                        *status_message = Some(t!("tui.import_failed", "e", e.to_string()));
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

/// Handle key input while an import/export modal is active.
#[allow(clippy::too_many_arguments)]
pub fn handle_io_key(
    key: KeyEvent,
    io_opt: &mut Option<IoPromptState>,
    view: &mut AppView,
    resolved: &crate::config::ResolvedConfig,
    home: &std::path::Path,
    raw_yaml: &mut String,
    cfg: &mut ConfigFile,
    probe_mgr: &mut ProbeManager,
    mutation_state: &mut crate::tui::app_state::TuiMutationState,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalCopyAction {
    None,
    Copied(String),
    SaveLog,
    Exited,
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
        (
            t!("ui.snippet_system_load"),
            "uptime && free -h".to_string(),
        ),
        (t!("tui.snippet_disk_usage"), "df -hT".to_string()),
        (t!("tui.snippet_listen_ports"), "ss -tulpn".to_string()),
        (
            t!("tui.snippet_recent_logs"),
            "journalctl -n 50 --no-pager".to_string(),
        ),
        (
            t!("ui.snippet_failed_service"),
            "systemctl --failed".to_string(),
        ),
        (
            t!("tui.snippet_running_containers"),
            "docker ps --format \"table {{.Names}}\\t{{.Status}}\\t{{.Ports}}\"".to_string(),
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
        local_cursor: 0,
        remote_cursor: 0,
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
                        *status_message = Some(t!("tui.snippet_name_cmd_empty"));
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
                                *status_message = Some(format!("Saved custom snippet: {title}"));
                            }
                            Err(e) => {
                                *status_message =
                                    Some(t!("tui.save_snippet_failed", "e", e.to_string()));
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
                        *status_message = Some(t!("tui.builtin_snippet_no_delete"));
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
                                *status_message =
                                    Some(format!("Deleted snippet: {}", removed.title));
                            }
                            Err(e) => {
                                *status_message =
                                    Some(t!("tui.delete_sync_failed", "e", e.to_string()));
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
                    *status_message = Some(format!("Sent snippet: {}", snip.title));
                } else {
                    *status_message = Some(t!("tui.need_session_tab"));
                }
            }
            *view = AppView::List;
        }
        KeyCode::Char('b' | 'B') => {
            if let Some(snip) = real_idx.and_then(|idx| state.items.get(idx)) {
                let sent = session_mgr.broadcast_command(&snip.command);
                *status_message = Some(t!(
                    "tui.broadcast_sent",
                    "name",
                    snip.title,
                    "count",
                    sent.to_string()
                ));
            }
            *view = AppView::List;
        }
        KeyCode::Tab | KeyCode::Char('e' | 'E') => {
            if let Some(snip) = real_idx.and_then(|idx| state.items.get(idx)) {
                session_mgr.compose_input = TextInput::new(&snip.command);
                session_mgr.focus = WorkspaceFocus::ComposeBar;
                *status_message = Some(format!("Filled broadcast bar: {}", snip.title));
            }
            *view = AppView::List;
        }
        _ => {}
    }
}

/// Handle copy/search mode and scrollback keys for the embedded terminal pane.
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

pub(crate) fn insert_str_at_cursor(value: &mut String, cursor: &mut usize, pasted: &str) {
    let mut ti = TextInput {
        value: std::mem::take(value),
        cursor: *cursor,
    };
    ti.insert_str(pasted);
    *value = ti.value;
    *cursor = ti.cursor;
}

pub(crate) fn visible_node_at_row(rows: &[TreeRow], row_idx: usize) -> Option<&VisibleNode> {
    match rows.get(row_idx) {
        Some(TreeRow::Node { visible, .. }) => Some(visible),
        _ => None,
    }
}

#[allow(dead_code)]
pub(crate) fn current_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Handle key input while command palette modal is active.
pub fn handle_command_palette_key(
    key: KeyEvent,
    state: &mut CommandPaletteState,
    view: &mut AppView,
) -> Option<PaletteAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => {
            *view = AppView::List;
            None
        }
        KeyCode::Enter => {
            *view = AppView::List;
            let filtered = state.filtered_indices();
            let real_idx =
                (!filtered.is_empty()).then(|| filtered[state.cursor.min(filtered.len() - 1)]);
            real_idx.and_then(|idx| state.items.get(idx).map(|item| item.action))
        }
        KeyCode::Up => {
            let filtered = state.filtered_indices();
            if !filtered.is_empty() {
                state.cursor = if state.cursor == 0 {
                    filtered.len() - 1
                } else {
                    state.cursor - 1
                };
            }
            None
        }
        KeyCode::Down => {
            let filtered = state.filtered_indices();
            if !filtered.is_empty() {
                state.cursor = (state.cursor + 1) % filtered.len();
            }
            None
        }
        KeyCode::Char('k' | 'p') if ctrl => {
            let filtered = state.filtered_indices();
            if !filtered.is_empty() {
                state.cursor = if state.cursor == 0 {
                    filtered.len() - 1
                } else {
                    state.cursor - 1
                };
            }
            None
        }
        KeyCode::Char('j' | 'n') if ctrl => {
            let filtered = state.filtered_indices();
            if !filtered.is_empty() {
                state.cursor = (state.cursor + 1) % filtered.len();
            }
            None
        }
        _ => {
            state.input.handle_edit_key(key);
            None
        }
    }
}
