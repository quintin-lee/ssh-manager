use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use ssh_manager::config::model::{AuthType, ConfigFile, Node, ProbeMode};
use ssh_manager::history::HistoryEntry;
use ssh_manager::import_export::decode_config_base64;
use ssh_manager::probe::ProbeStatus;
use ssh_manager::ssh::InteractionPrompt;
use ssh_manager::tui::filter::{
    build_visible_nodes, build_visible_nodes_in_group, collect_group_counts, cycle_group_filter,
    highlight_byte_ranges, SortMode,
};
use ssh_manager::tui::form::{FormField, NodeFormState};
use ssh_manager::tui::input::TextInput;
use ssh_manager::tui::render::{
    compute_sidebar_width, compute_terminal_pane_sizes, compute_workspace_layout,
    format_relative_time, pad_to_display_width, render_app, truncate_display_width, AppView,
    AuthPromptKind, AuthPromptModalState, CommandPaletteState, PaletteAction, RenderContext,
    ToastLevel, TunnelModalState, SIDEBAR_WIDTH_DEFAULT_PCT, SIDEBAR_WIDTH_MAX_PCT,
    SIDEBAR_WIDTH_MIN_PCT,
};
use ssh_manager::tui::session::{
    ActiveTunnelInfo, SessionCmd, SessionEvent, SessionManager, SplitMode, SplitPane, TabStatus,
    TunnelReq, WorkspaceFocus,
};
fn init_i18n() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = ssh_manager::i18n::I18n::init("en-US");
    });
}

use ssh_manager::tui::sftp::{
    complete_goto_path, format_eta_secs, handle_sftp_key, handle_sftp_mouse,
    resolve_local_goto_path, resolve_remote_goto_path, FileItem, SftpModalState, SftpPane,
    SftpPromptMode, SftpWorkerCmd, SftpWorkerEvent, TransferJobStatus,
};
use ssh_manager::tui::terminal::{
    encode_key_event, encode_osc52_copy, format_terminal_paste, MouseTrackingMode, TermScreen,
};
use ssh_manager::tui::theme::{load_theme, save_theme, ThemePalette, THEME_NAMES};
use ssh_manager::tui::tree::{build_tree_rows, nth_shortcut_node, TreeRow};
use ssh_manager::tui::{
    collect_form_candidates, handle_auth_prompt_key, handle_command_palette_key,
    handle_export_io_key, handle_form_input_key, handle_import_io_key, handle_list_key_event,
    handle_snippets_key, handle_terminal_copy_or_scroll_key, handle_tunnels_key,
    handle_workspace_global_key, handle_workspace_mouse_event, list_view_plain_shortcut,
    load_sidebar_width_pct, load_snippets_for_config, open_export_prompt, open_import_prompt,
    open_tunnels_modal, resolve_history_node, save_sidebar_width_pct, save_terminal_log_in_dir,
    ActiveAuthPrompt, AuthPromptOutcome, ListCommand, ListPlainShortcut, ListUiState, MouseAction,
    MouseInteractionState, StatusToast, TerminalCopyAction, TuiPrompter,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use tempfile::TempDir;
use tokio::sync::mpsc;

fn mk_node(name: &str, group: &str, host: &str, tags: &str, jump: Option<&str>) -> Node {
    Node {
        name: name.to_string(),
        group: group.to_string(),
        host: host.to_string(),
        port: 22,
        user: "ops".to_string(),
        auth_type: AuthType::Key,
        pass: String::new(),
        keypath: "~/.ssh/id_ed25519".to_string(),
        tags: tags.to_string(),
        jump: jump.map(str::to_string),
        probe: None,
        keepalive_secs: None,
        forwards: Vec::new(),
    }
}

#[test]
fn test_all_12_themes_loaded_and_persisted() {
    init_i18n();
    let expected = [
        "dark",
        "light",
        "ocean",
        "sunset",
        "forest",
        "monokai",
        "nord",
        "dracula",
        "gruvbox",
        "tokyo-night",
        "catppuccin",
        "ayu",
    ];
    assert_eq!(THEME_NAMES, expected);

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    for name in expected {
        let p = ThemePalette::by_name(name).unwrap();
        assert_eq!(p.name, name);
        save_theme(&cfg_path, name).unwrap();
        let loaded = load_theme(&cfg_path);
        assert_eq!(loaded.name, name);
    }
}

#[test]
fn test_filter_keyword_and_tag_with_highlight_ranges() {
    init_i18n();
    let nodes = vec![
        mk_node("生产-Web-01", "Prod", "10.0.0.1", "prod,web", None),
        mk_node("生产-DB-01", "Prod", "10.0.0.2", "prod,db", Some("bastion")),
        mk_node("开发-API", "Dev", "192.168.1.9", "dev", None),
    ];
    let statuses = HashMap::new();

    let by_tag = build_visible_nodes(&nodes, "#prod db", SortMode::Group, &statuses);
    assert_eq!(by_tag.len(), 1);
    assert_eq!(by_tag[0].original_id, 2);

    let ranges = highlight_byte_ranges("prod-web-01", "web #prod");
    assert_eq!(ranges, vec![(5, 8)]);
}

#[test]
fn test_sort_modes_group_name_status() {
    init_i18n();
    let nodes = vec![
        mk_node("zeta", "B-Group", "10.0.0.1", "", None),
        mk_node("alpha", "A-Group", "10.0.0.2", "", None),
        mk_node("beta", "A-Group", "10.0.0.3", "", None),
    ];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Down);
    statuses.insert(3usize, ProbeStatus::Checking);

    let by_group: Vec<String> = build_visible_nodes(&nodes, "", SortMode::Group, &statuses)
        .into_iter()
        .map(|v| v.node.name)
        .collect();
    assert_eq!(by_group, vec!["alpha", "beta", "zeta"]);

    let by_name: Vec<String> = build_visible_nodes(&nodes, "", SortMode::Name, &statuses)
        .into_iter()
        .map(|v| v.node.name)
        .collect();
    assert_eq!(by_name, vec!["alpha", "beta", "zeta"]);

    let by_status: Vec<String> = build_visible_nodes(&nodes, "", SortMode::Status, &statuses)
        .into_iter()
        .map(|v| v.node.name)
        .collect();
    assert_eq!(by_status, vec!["zeta", "beta", "alpha"]);
}

#[test]
fn test_cjk_display_width_truncation_and_padding() {
    init_i18n();
    let mixed = "生产环境Web节点01";
    let truncated = truncate_display_width(mixed, 10);
    assert!(unicode_width::UnicodeWidthStr::width(truncated.as_str()) <= 10);
    assert!(truncated.ends_with("..."));

    let padded = pad_to_display_width("中文ab", 10);
    assert_eq!(unicode_width::UnicodeWidthStr::width(padded.as_str()), 10);
}

#[test]
fn test_form_add_edit_jump_probe_and_undo_delete_buffer() {
    init_i18n();
    let mut form = NodeFormState::new_add();
    form.set_field(FormField::Name, "app-1");
    form.set_field(FormField::Host, "10.1.1.5");
    form.set_field(FormField::Port, "2222");
    form.set_field(FormField::User, "ubuntu");
    form.set_field(FormField::Jump, "bastion");
    form.set_field(FormField::Probe, "none");
    let built = form.to_node().unwrap();
    assert_eq!(built.name, "app-1");
    assert_eq!(built.port, 2222);
    assert_eq!(built.jump.as_deref(), Some("bastion"));
    assert_eq!(built.probe, Some(ProbeMode::None));

    let mut edit_form = NodeFormState::from_node(1, &built);
    edit_form.set_field(FormField::Port, "bad-port");
    assert!(edit_form.to_node().is_err());
}

#[test]
fn test_tui_state_undo_invalidation_and_paste_sanitization() {
    init_i18n();
    let mut state = ssh_manager::tui::TuiMutationState::default();
    state.record_delete_snapshot("nodes:\n  - name: old\n".to_string());
    assert!(state.has_undo());
    state.invalidate_undo();
    assert!(!state.has_undo());

    let pasted = ssh_manager::tui::sanitize_base64_paste("bm9k\nZXM6\r\n");
    assert_eq!(pasted, "bm9kZXM6");
}

#[test]
fn test_tui_suspend_sequence_restores_cursor_visibility() {
    init_i18n();
    let mut buf = Vec::new();
    ssh_manager::tui::write_suspend_sequence(&mut buf).unwrap();
    let seq = String::from_utf8_lossy(&buf);
    assert!(
        seq.contains("\x1b[?25h"),
        "suspend sequence must emit DECTCEM show-cursor (\\x1b[?25h), got: {seq:?}"
    );
    assert!(
        seq.contains("\x1b[?1049l"),
        "suspend sequence must leave alternate screen, got: {seq:?}"
    );
}

fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
    let mut rendered = String::new();
    let mut skip_next = false;
    for cell in buf.content() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let sym = cell.symbol();
        rendered.push_str(sym);
        if unicode_width::UnicodeWidthStr::width(sym) >= 2 {
            skip_next = true;
        }
    }
    rendered
}

#[test]
fn test_ratatui_test_backend_renders_cards_preview_and_help() {
    init_i18n();
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node(
            "Production App",
            "Prod",
            "10.0.0.10",
            "prod,api",
            Some("bastion"),
        ),
    ];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Up);
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);
    let theme = ThemePalette::by_name("tokyo-night").unwrap();

    for view in [AppView::List, AppView::Preview, AppView::Help] {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let history = vec![HistoryEntry {
            name: "Production App".to_string(),
            host: "10.0.0.10".to_string(),
            ts: 1_700_000_000,
        }];
        let ctx = RenderContext {
            view,
            visible: &visible,
            tree_rows: &tree_rows,
            selected_idx: 3,
            scroll_offset: 0,
            sidebar_visible: true,
            sidebar_width_pct: 34,
            filter_key: "",
            filter_cursor: 0,
            group_filter: None,
            searching: false,
            delete_mode: false,
            sort_mode: SortMode::Group,
            theme: &theme,
            statuses: &statuses,
            history: &history,
            history_cursor: 0,
            now_ts: 1_700_000_300,
            theme_cursor: 0,
            form: None,
            io_prompt: None,
            sessions: None,
            status_message: None,
            status_level: None,
            total_nodes: nodes.len(),
            config_path: "~/.config/ssh-manager/config.yaml",
            cfg: &ConfigFile {
                lang: None,
                nodes: nodes.clone(),
            },
            connecting: None,
            auth_prompt: None,
            snippets: None,
            palette: None,
            sftp: None,
            latencies: None,
            tunnels: None,
            config_menu: None,
        };
        terminal.draw(|f| render_app(f, &ctx)).unwrap();
        let rendered = buffer_text(terminal.backend().buffer());
        match view {
            AppView::List => {
                assert!(rendered.contains("Production App"));
                assert!(rendered.contains("bastion"));
                assert!(rendered.contains("Enter"));
            }
            AppView::Preview => {
                assert!(rendered.contains("10.0.0.10"));
                assert!(rendered.contains("bastion"));
            }
            AppView::Help => {
                assert!(rendered.contains("SSH Manager"));
            }
            _ => {}
        }
    }
}

#[test]
fn test_ratatui_theme_picker_form_and_full_row_highlight() {
    init_i18n();
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node(
            "Production App",
            "Prod",
            "10.0.0.10",
            "prod,api",
            Some("bastion"),
        ),
    ];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Down);
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);
    let theme = ThemePalette::by_name("catppuccin").unwrap();

    // Verify full-width row highlight extends to the trailing empty area of the selected row.
    // Use narrow width (<90) to check single-pane trailing cell, then wide (>=90) for split layout.
    let backend = TestBackend::new(84, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let list_ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: nodes.len(),
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &ConfigFile {
            lang: None,
            nodes: nodes.clone(),
        },
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &list_ctx)).unwrap();
    let buf = terminal.backend().buffer();
    // List starts at y=3 (header 0..3), inner starts at y=4, selected_idx=1 is at y=5.
    let trailing_cell = buf.cell((80, 5)).unwrap();
    assert_eq!(trailing_cell.bg, theme.sel_bg);

    // Verify ThemePicker renders color swatches and theme labels.
    let theme_ctx = RenderContext {
        view: AppView::ThemePicker,
        theme_cursor: 9,
        ..list_ctx
    };
    terminal.draw(|f| render_app(f, &theme_ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("TokyoNight"));
    assert!(rendered.contains("Catppuccin"));
    assert!(rendered.contains("██"));

    // Verify Form modal renders cleanly on 80x24 terminals.
    let small_backend = TestBackend::new(80, 24);
    let mut small_term = Terminal::new(small_backend).unwrap();
    let form = NodeFormState::new_add();
    let form_ctx = RenderContext {
        view: AppView::Form,
        form: Some(&form),
        ..list_ctx
    };
    small_term.draw(|f| render_app(f, &form_ctx)).unwrap();
    let form_text = buffer_text(small_term.backend().buffer());
    assert!(form_text.contains("Add new node"));
    assert!(form_text.contains("Probe"));
    assert!(form_text.contains("Save") || form_text.contains("Ctrl"));
}

#[test]
fn test_text_input_utf8_cursor_navigation_and_editing() {
    init_i18n();
    let mut input = TextInput::new("生产ab");
    assert_eq!(input.cursor, "生产ab".len());

    // Move left across ASCII and multi-byte CJK chars.
    input.handle_edit_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    input.handle_edit_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    input.handle_edit_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    input.insert_char('X');
    assert_eq!(input.value, "生X产ab");

    // Delete forward removes '产', backspace removes 'X'.
    input.handle_edit_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(input.value, "生Xab");
    input.handle_edit_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(input.value, "生ab");

    // Ctrl+A / Ctrl+E / insert_str / Ctrl+U.
    input.handle_edit_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    input.insert_str("12");
    assert_eq!(input.value, "生ab12");
    input.handle_edit_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    input.insert_char('0');
    assert_eq!(input.value, "0生ab12");
    input.handle_edit_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(input.is_empty());
    assert_eq!(input.cursor, 0);
}

#[test]
fn test_form_clone_and_choice_cycling() {
    init_i18n();
    let mut base = mk_node("web-prod", "Prod", "10.0.0.10", "web,prod", Some("bastion"));
    base.probe = Some(ProbeMode::Tcp);

    let mut cloned = NodeFormState::new_clone(&base);
    assert_eq!(cloned.edit_id, None);
    assert_eq!(cloned.get_field(FormField::Name), "web-prod-copy");
    assert_eq!(cloned.get_field(FormField::Host), "10.0.0.10");
    assert_eq!(cloned.get_field(FormField::Jump), "bastion");
    assert_eq!(cloned.get_field(FormField::Probe), "tcp");

    // AuthType toggles between key and pass.
    cloned.focused = NodeFormState::field_index(FormField::AuthType);
    assert!(cloned.cycle_active_choice(true));
    assert_eq!(cloned.get_field(FormField::AuthType), "pass");
    assert!(cloned.cycle_active_choice(false));
    assert_eq!(cloned.get_field(FormField::AuthType), "key");

    // Probe cycles "" -> "tcp" -> "none" -> "".
    cloned.focused = NodeFormState::field_index(FormField::Probe);
    assert!(cloned.cycle_active_choice(true));
    assert_eq!(cloned.get_field(FormField::Probe), "none");
    assert!(cloned.cycle_active_choice(true));
    assert_eq!(cloned.get_field(FormField::Probe), "");
    assert!(cloned.cycle_active_choice(true));
    assert_eq!(cloned.get_field(FormField::Probe), "tcp");
    assert!(cloned.cycle_active_choice(false));
    assert_eq!(cloned.get_field(FormField::Probe), "");
}

#[test]
fn test_history_lookup_and_interactive_modal_rendering() {
    init_i18n();
    let nodes = vec![
        mk_node("web-1", "Prod", "10.0.0.1", "web", None),
        mk_node("db-1", "Prod", "10.0.0.2", "db", None),
    ];
    let cfg = ConfigFile {
        lang: None,
        nodes: nodes.clone(),
    };

    assert_eq!(
        resolve_history_node(
            &cfg,
            &HistoryEntry {
                name: "db-1".into(),
                host: "10.0.0.2".into(),
                ts: 100,
            }
        )
        .map(|n| n.host.as_str()),
        Some("10.0.0.2")
    );
    assert_eq!(
        resolve_history_node(
            &cfg,
            &HistoryEntry {
                name: "web-1".into(),
                host: "10.0.0.99".into(),
                ts: 100,
            }
        )
        .map(|n| n.name.as_str()),
        Some("web-1")
    );
    assert!(resolve_history_node(
        &cfg,
        &HistoryEntry {
            name: "missing".into(),
            host: "10.0.0.3".into(),
            ts: 100,
        }
    )
    .is_none());

    assert_eq!(format_relative_time(1000, 1020), "just now");
    assert_eq!(format_relative_time(1000, 1300), "5 minutes ago");
    assert_eq!(format_relative_time(1000, 8200), "2 hours ago");
    assert_eq!(format_relative_time(1000, 1000 + 3 * 86_400), "3 days ago");

    let statuses = HashMap::new();
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);
    let theme = ThemePalette::by_name("dark").unwrap();
    let history = vec![
        HistoryEntry {
            name: "web-1".into(),
            host: "10.0.0.1".into(),
            ts: 1_700_000_000,
        },
        HistoryEntry {
            name: "db-1".into(),
            host: "10.0.0.2".into(),
            ts: 1_699_999_700,
        },
    ];

    let backend = TestBackend::new(100, 26);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::History,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 0,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &history,
        history_cursor: 1,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: nodes.len(),
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Recent connections"));
    assert!(rendered.contains("5 minutes ago"));
    assert!(rendered.contains("connect directly"));
}

#[test]
fn test_search_mode_isolates_shortcuts_and_preserves_filter_on_lock() {
    init_i18n();
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node("prod-web", "Prod", "10.0.0.10", "prod,web", None),
        mk_node("prod-db", "Prod", "10.0.0.11", "prod,db", None),
    ];
    let statuses = HashMap::new();
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);
    let mut state = ListUiState::default();

    // Normal mode: shortcut letters trigger commands instead of mutating filter.
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        &tree_rows,
    );
    assert_eq!(cmd, ListCommand::OpenPreview);
    assert!(state.filter.is_empty());

    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        &tree_rows,
    );
    assert_eq!(cmd, ListCommand::None);
    assert_eq!(state.selected_idx, 1);

    // Enter search mode with '/'.
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        &tree_rows,
    );
    assert_eq!(cmd, ListCommand::None);
    assert!(state.searching);

    // Typing shortcut letters ('p', 'r', 'q', 'd', '1') goes strictly into filter text.
    for ch in ['p', 'r', 'o', 'd', '1', 'q'] {
        let (cmd, _) = handle_list_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &tree_rows,
        );
        assert_eq!(cmd, ListCommand::None);
    }
    assert_eq!(state.filter.as_str(), "prod1q");
    assert!(state.searching);

    // Enter locks the filter and returns to normal mode.
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &tree_rows,
    );
    assert_eq!(cmd, ListCommand::None);
    assert!(!state.searching);
    assert_eq!(state.filter.as_str(), "prod1q");

    // In normal mode WITH active filter, shortcuts still work on the filtered list!
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        &tree_rows,
    );
    assert_eq!(cmd, ListCommand::OpenEdit);

    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
        &tree_rows,
    );
    assert_eq!(cmd, ListCommand::ConnectIndex(0));

    // Ctrl+F re-enters search mode without losing existing filter; Esc clears and exits.
    handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        &tree_rows,
    );
    assert!(state.searching);
    handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &tree_rows,
    );
    assert!(!state.searching);
    assert!(state.filter.is_empty());
}

#[test]
fn test_search_mode_rendering_header_and_footer() {
    init_i18n();
    let nodes = vec![mk_node("prod-api", "Prod", "10.0.0.10", "prod", None)];
    let statuses = HashMap::new();
    let visible = build_visible_nodes(&nodes, "prod", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, true);
    let theme = ThemePalette::by_name("dark").unwrap();
    let cfg = ConfigFile {
        lang: None,
        nodes: nodes.clone(),
    };

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 0,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "prod",
        filter_cursor: 4,
        group_filter: None,
        searching: true,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: nodes.len(),
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Search:"));
    assert!(rendered.contains("Lock filter"));
}

#[test]
fn test_group_counts_cycling_and_list_group_rendering() {
    init_i18n();
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node("prod-web", "Prod", "10.0.0.10", "prod,web", Some("bastion")),
        mk_node("prod-db", "Prod", "10.0.0.11", "prod,db", Some("bastion")),
    ];
    let counts = collect_group_counts(&nodes);
    assert_eq!(
        counts,
        vec![("Infra".to_string(), 1), ("Prod".to_string(), 2)]
    );

    // Cycle forward: None -> Infra -> Prod -> None
    let g1 = cycle_group_filter(&nodes, None, true);
    assert_eq!(g1.as_deref(), Some("Infra"));
    let g2 = cycle_group_filter(&nodes, g1.as_deref(), true);
    assert_eq!(g2.as_deref(), Some("Prod"));
    let g3 = cycle_group_filter(&nodes, g2.as_deref(), true);
    assert_eq!(g3, None);
    // Cycle backward from None -> Prod
    let gb = cycle_group_filter(&nodes, None, false);
    assert_eq!(gb.as_deref(), Some("Prod"));

    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Up);
    statuses.insert(3usize, ProbeStatus::Down);

    // @group search token matches group
    let at_prod = build_visible_nodes(&nodes, "@prod", SortMode::Group, &statuses);
    assert_eq!(at_prod.len(), 2);

    // Group filter narrows visible nodes
    let prod_only =
        build_visible_nodes_in_group(&nodes, "", Some("Prod"), SortMode::Group, &statuses);
    assert_eq!(prod_only.len(), 2);
    assert!(prod_only.iter().all(|v| v.node.group == "Prod"));

    let prod_rows = build_tree_rows(
        &prod_only,
        &statuses,
        &HashSet::new(),
        SortMode::Group,
        false,
    );

    // Tab / [ / ] trigger CycleGroup commands and Esc clears group_filter
    let mut state = ListUiState::default();
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &prod_rows,
    );
    assert_eq!(cmd, ListCommand::CycleGroup(true));
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE),
        &prod_rows,
    );
    assert_eq!(cmd, ListCommand::CycleGroup(false));
    state.group_filter = Some("Prod".to_string());
    handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &prod_rows,
    );
    assert_eq!(state.group_filter, None);

    // Render narrow (<90) single-pane list to verify [Prod] row badge & tabs
    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let cfg = ConfigFile {
        lang: None,
        nodes: nodes.clone(),
    };
    let narrow_backend = TestBackend::new(86, 24);
    let mut narrow_term = Terminal::new(narrow_backend).unwrap();
    let narrow_ctx = RenderContext {
        view: AppView::List,
        visible: &prod_only,
        tree_rows: &prod_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: Some("Prod"),
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: nodes.len(),
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    narrow_term.draw(|f| render_app(f, &narrow_ctx)).unwrap();
    let narrow_text = buffer_text(narrow_term.backend().buffer());
    assert!(narrow_text.contains("All 3"));
    assert!(narrow_text.contains("Infra 1"));
    assert!(narrow_text.contains("Prod 2"));
    assert!(narrow_text.contains("[Prod]"));
    assert!(narrow_text.contains("Prod (1/2 Online)"));
}

#[test]
fn test_xshell_tree_collapse_expand_and_split_inspector() {
    init_i18n();
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node("prod-web", "Prod", "10.0.0.10", "prod,web", Some("bastion")),
        mk_node("prod-db", "Prod", "10.0.0.11", "prod,db", Some("bastion")),
    ];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Up);
    statuses.insert(3usize, ProbeStatus::Down);

    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let mut collapsed = HashSet::new();
    let rows = build_tree_rows(&visible, &statuses, &collapsed, SortMode::Group, false);
    // Rows: [Header(Infra), Node(bastion), Header(Prod), Node(prod-web), Node(prod-db)]
    assert_eq!(rows.len(), 5);
    assert!(matches!(rows[0], TreeRow::GroupHeader { ref group, .. } if group == "Infra"));
    assert_eq!(
        nth_shortcut_node(&rows, 1).map(|v| v.node.name.as_str()),
        Some("prod-db")
    );

    // Collapse "Infra" via Enter on header row 0
    let mut state = ListUiState::default();
    let (cmd, _) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &rows,
    );
    assert_eq!(cmd, ListCommand::None);
    assert!(state.collapsed_groups.contains("Infra"));

    collapsed = state.collapsed_groups.clone();
    let collapsed_rows = build_tree_rows(&visible, &statuses, &collapsed, SortMode::Group, false);
    // Rows: [Header(Infra), Header(Prod), Node(prod-web), Node(prod-db)]
    assert_eq!(collapsed_rows.len(), 4);
    // Auto-expand when filtering overrides collapsed_groups
    let expanded_for_search =
        build_tree_rows(&visible, &statuses, &collapsed, SortMode::Group, true);
    assert_eq!(expanded_for_search.len(), 5);

    // Toggle sidebar visibility with '\\'
    let (_, msg) = handle_list_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::NONE),
        &collapsed_rows,
    );
    assert!(!state.sidebar_visible);
    assert!(msg.unwrap().contains("Left session tree hidden"));

    // Render wide split layout (>=90 cols) with Prod node selected (index 3 in full rows)
    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let cfg = ConfigFile {
        lang: None,
        nodes: nodes.clone(),
    };
    let wide_backend = TestBackend::new(115, 28);
    let mut wide_term = Terminal::new(wide_backend).unwrap();
    let wide_ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &rows,
        selected_idx: 4, // prod-web
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[HistoryEntry {
            name: "prod-web".into(),
            host: "10.0.0.10".into(),
            ts: 1_700_000_000,
        }],
        history_cursor: 0,
        now_ts: 1_700_000_120,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: nodes.len(),
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    wide_term.draw(|f| render_app(f, &wide_ctx)).unwrap();
    let wide_text = buffer_text(wide_term.backend().buffer());
    assert!(wide_text.contains("Session details & topology"));
    assert!(wide_text.contains("Connection chain topology"));
    assert!(wide_text.contains("bastion(1.2.3.4:22)"));
    assert!(wide_text.contains("2 minutes ago"));
}

#[test]
fn test_term_screen_ansi_colors_cjk_alt_screen_and_resize() {
    init_i18n();
    let mut term = TermScreen::new(30, 8);
    // Test TrueColor SGR, 256-color SGR, CJK wide chars, and OSC title
    term.feed_bytes(
        b"\x1b]0;prod-shell\x07\x1b[38;2;255;100;50m\xe7\x94\x9f\xe4\xba\xa7\x1b[0m OK\r\n",
    );
    assert_eq!(term.title, "prod-shell");
    let text = term.visible_text();
    assert!(text.contains("生产 OK"));
    let first = term.cell_at(0, 0).unwrap();
    assert_eq!(first.ch, '生');
    assert_eq!(first.width, 2);
    assert_eq!(first.fg, ratatui::style::Color::Rgb(255, 100, 50));
    let cont = term.cell_at(1, 0).unwrap();
    assert_eq!(cont.width, 0);

    // Alternate screen preserves primary screen contents
    term.feed_bytes(b"\x1b[?1049h\x1b[2J\x1b[1;1HAltMode");
    assert!(term.visible_text().contains("AltMode"));
    assert!(!term.visible_text().contains("生产 OK"));
    term.feed_bytes(b"\x1b[?1049l");
    assert!(term.visible_text().contains("生产 OK"));

    // Fragmented UTF-8 across chunks + resize
    term.feed_bytes(&[0xE4, 0xB8]);
    term.feed_bytes(&[0xAD]);
    assert!(term.visible_text().contains("中"));
    term.resize(20, 6);
    assert_eq!(term.size(), (20, 6));

    // Key encoding checks
    assert_eq!(
        encode_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), false),
        b"\r"
    );
    assert_eq!(
        encode_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), false),
        b"\x1b[A"
    );
    assert_eq!(
        encode_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true),
        b"\x1bOA"
    );
    assert_eq!(
        encode_key_event(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            false
        ),
        vec![0x03]
    );
}

#[test]
fn test_session_manager_tabs_split_broadcast_and_unread() {
    init_i18n();
    let mut mgr = SessionManager::new();
    let tx_event = mgr.event_sender();
    let (cmd_tx1, mut cmd_rx1) = mpsc::unbounded_channel::<SessionCmd>();
    let (cmd_tx2, mut cmd_rx2) = mpsc::unbounded_channel::<SessionCmd>();

    let n1 = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let n2 = mk_node("db-1", "Prod", "10.0.0.2", "db", None);
    let id1 = mgr.add_tab(n1, 60, 20, cmd_tx1);
    let id2 = mgr.add_tab(n2, 60, 20, cmd_tx2);

    assert_eq!(mgr.tabs.len(), 2);
    assert_eq!(mgr.active_tab, 1); // newest tab focused
    assert_eq!(mgr.focus, WorkspaceFocus::Terminal);

    // Output to inactive tab id1 marks unread
    tx_event
        .send(SessionEvent::Output {
            id: id1,
            bytes: b"nginx ok\r\n".to_vec(),
        })
        .unwrap();
    tx_event
        .send(SessionEvent::Output {
            id: id2,
            bytes: b"postgres ready\r\n".to_vec(),
        })
        .unwrap();
    assert!(mgr.poll_events());
    assert!(mgr.tabs[0].unread);
    assert!(!mgr.tabs[1].unread);

    // Split mode activates both panes and clears unread on secondary
    let mode = mgr.cycle_split_mode().unwrap();
    assert_eq!(mode, SplitMode::Horizontal);
    assert_eq!(mgr.secondary_tab, 0);
    assert!(!mgr.tabs[0].unread);

    // Broadcast command sends to both active tabs
    let sent = mgr.broadcast_command("uptime");
    assert_eq!(sent, 2);
    assert_eq!(
        cmd_rx1.try_recv().unwrap(),
        SessionCmd::Data(b"uptime\r".to_vec())
    );
    assert_eq!(
        cmd_rx2.try_recv().unwrap(),
        SessionCmd::Data(b"uptime\r".to_vec())
    );

    // Global keys toggle Sidebar <-> Terminal and switch panes
    let mut list_state = ListUiState::default();
    let mut msg = None;
    assert!(handle_workspace_global_key(
        KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        &mut list_state,
        &mut mgr,
        &mut msg,
    ));
    assert_eq!(mgr.focus, WorkspaceFocus::Sidebar);
    assert!(handle_workspace_global_key(
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT),
        &mut list_state,
        &mut mgr,
        &mut msg,
    ));
    assert_eq!(mgr.active_pane, SplitPane::Secondary);

    // Close focused tab cleanly notifies channel and falls back to Single mode
    let closed = mgr.close_focused_tab();
    assert_eq!(closed.as_deref(), Some("web-1"));
    assert_eq!(cmd_rx1.try_recv().unwrap(), SessionCmd::Close);
    assert_eq!(mgr.split_mode, SplitMode::Single);
    assert_eq!(mgr.tabs.len(), 1);

    // Exited event updates remaining tab status
    tx_event
        .send(SessionEvent::Exited { id: id2, code: 0 })
        .unwrap();
    assert!(mgr.poll_events());
    assert_eq!(mgr.tabs[0].status, TabStatus::Exited(0));
}

#[test]
fn test_xshell_multi_tab_and_split_pane_rendering() {
    init_i18n();
    let n1 = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let n2 = mk_node("db-1", "Prod", "10.0.0.2", "db", None);
    let nodes = vec![n1.clone(), n2.clone()];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Up);

    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);

    let mut mgr = SessionManager::new();
    let tx_event = mgr.event_sender();
    let (cmd_tx1, _rx1) = mpsc::unbounded_channel();
    let (cmd_tx2, _rx2) = mpsc::unbounded_channel();
    let id1 = mgr.add_tab(n1, 40, 16, cmd_tx1);
    let id2 = mgr.add_tab(n2, 40, 16, cmd_tx2);

    tx_event
        .send(SessionEvent::Output {
            id: id1,
            bytes: b"root@web-1:~# ".to_vec(),
        })
        .unwrap();
    tx_event
        .send(SessionEvent::Output {
            id: id2,
            bytes: b"root@db-1:~# ".to_vec(),
        })
        .unwrap();
    mgr.poll_events();
    mgr.cycle_split_mode().unwrap();
    mgr.focus = WorkspaceFocus::ComposeBar;
    mgr.compose_input.set("df -h");

    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let cfg = ConfigFile { lang: None, nodes };
    let backend = TestBackend::new(120, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: None,
        status_level: None,
        total_nodes: 2,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("1: web-1"));
    assert!(rendered.contains("2: db-1"));
    assert!(rendered.contains("[Horizontal split]"));
    assert!(rendered.contains("root@web-1"));
    assert!(rendered.contains("root@db-1"));
    assert!(rendered.contains("Command broadcast bar"));
    assert!(rendered.contains("df -h"));
}

#[test]
fn test_terminal_scrollback_viewing_and_indicator() {
    init_i18n();
    let n1 = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let nodes = vec![n1.clone()];
    let statuses = HashMap::new();
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);

    let mut mgr = SessionManager::new();
    let tx_event = mgr.event_sender();
    let (cmd_tx, _rx) = mpsc::unbounded_channel();
    let id = mgr.add_tab(n1, 60, 12, cmd_tx);

    let mut payload = String::new();
    for i in 1..=30 {
        payload.push_str(&format!("LINE-{i:02}\r\n"));
    }
    tx_event
        .send(SessionEvent::Output {
            id,
            bytes: payload.into_bytes(),
        })
        .unwrap();
    mgr.poll_events();

    // Scroll up 15 lines into scrollback history
    mgr.tabs[0].screen.scroll_up_view(15);
    assert!(mgr.tabs[0].screen.view_offset() > 0);

    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let cfg = ConfigFile { lang: None, nodes };
    let backend = TestBackend::new(110, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let scrolled_text = buffer_text(terminal.backend().buffer());
    assert!(scrolled_text.contains("Rollback +"));
    assert!(scrolled_text.contains("LINE-0"));

    mgr.tabs[0].screen.reset_view_scroll();
    assert_eq!(mgr.tabs[0].screen.view_offset(), 0);
}

#[test]
fn test_export_menu_modes_render_redacted_base64_and_files() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let mut n1 = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    n1.pass = "SuperSecret123".to_string();
    let mut n2 = mk_node("db-1", "Prod", "10.0.0.2", "db", Some("web-1"));
    n2.pass = "(env:DB_PASS)".to_string();
    let raw_yaml = "nodes:\n  - name: web-1\n    pass: \"SuperSecret123\"\n  - name: db-1\n    pass: \"(env:DB_PASS)\"\n";
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1, n2],
    };

    // 1. Render ExportMenu choose screen + press '2' (Redacted Base64)
    let mut io_opt = Some(open_export_prompt());
    let mut view = AppView::ExportMenu;
    let mut status = None;

    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let statuses = HashMap::new();
    let ctx = RenderContext {
        view,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: io_opt.as_ref(),
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 2,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let modal_text = buffer_text(terminal.backend().buffer());
    assert!(modal_text.contains("Base64 masked"));
    assert!(modal_text.contains("SSH Config"));

    handle_export_io_key(
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
        &mut io_opt,
        &mut view,
        tmp.path(),
        raw_yaml,
        &cfg,
        &mut status,
    );
    let b64 = io_opt.as_ref().unwrap().output_preview.as_ref().unwrap();
    let decoded = decode_config_base64(b64).unwrap();
    assert!(!decoded.contains("SuperSecret123"));
    assert!(decoded.contains("***REDACTED***"));
    assert!(decoded.contains("(env:DB_PASS)"));

    // 2. Press '4' -> export OpenSSH config file
    let mut io_ssh = Some(open_export_prompt());
    handle_export_io_key(
        KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE),
        &mut io_ssh,
        &mut view,
        tmp.path(),
        raw_yaml,
        &cfg,
        &mut status,
    );
    let out_ssh_path = tmp.path().join("exported_ssh_config");
    for ch in out_ssh_path.to_string_lossy().chars() {
        handle_export_io_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut io_ssh,
            &mut view,
            tmp.path(),
            raw_yaml,
            &cfg,
            &mut status,
        );
    }
    handle_export_io_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut io_ssh,
        &mut view,
        tmp.path(),
        raw_yaml,
        &cfg,
        &mut status,
    );
    assert!(io_ssh.is_none());
    assert_eq!(view, AppView::List);
    let exported_ssh = std::fs::read_to_string(&out_ssh_path).unwrap();
    assert!(exported_ssh.contains("Host web-1"));
    assert!(exported_ssh.contains("ProxyJump web-1"));

    // 3. Press '1' -> full Base64 retains plaintext
    let mut io_full = Some(open_export_prompt());
    handle_export_io_key(
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
        &mut io_full,
        &mut view,
        tmp.path(),
        raw_yaml,
        &cfg,
        &mut status,
    );
    let full_b64 = io_full.as_ref().unwrap().output_preview.as_ref().unwrap();
    assert!(decode_config_base64(full_b64)
        .unwrap()
        .contains("SuperSecret123"));
}

#[test]
fn test_terminal_copy_mode_selection_osc52_and_scrollback_search() {
    init_i18n();
    let mut screen = TermScreen::new(40, 6);
    for i in 1..=12 {
        let line = match i {
            2 => "WARN: disk-usage 95% 日志告警\r\n".to_string(),
            8 => "warn: cpu-load high\r\n".to_string(),
            _ => format!("info-line-{i:02}\r\n"),
        };
        screen.feed_bytes(line.as_bytes());
    }

    // F7 enters terminal search typing mode
    assert_eq!(
        handle_terminal_copy_or_scroll_key(
            &mut screen,
            KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE)
        ),
        Some(TerminalCopyAction::None)
    );
    assert!(screen.copy_mode.as_ref().unwrap().search_typing);

    for ch in "warn".chars() {
        handle_terminal_copy_or_scroll_key(
            &mut screen,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
        );
    }
    let cm = screen.copy_mode.as_ref().unwrap();
    assert_eq!(cm.matches.len(), 2);

    // Confirm search typing, then cycle matches cleanly into scrollback history
    handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    assert!(!screen.copy_mode.as_ref().unwrap().search_typing);
    let first_jump = screen.copy_mode.as_ref().unwrap().active_match;
    handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    );
    let second_jump = screen.copy_mode.as_ref().unwrap().active_match;
    assert_ne!(first_jump, second_jump);
    assert!(screen.view_offset() > 0);

    // Toggle backward and back to scrollback WARN row, select to line end ($), and yank
    handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT),
    );
    handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    );
    handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
    );
    handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Char('$'), KeyModifiers::NONE),
    );
    let copied_action = handle_terminal_copy_or_scroll_key(
        &mut screen,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    );
    match copied_action {
        Some(TerminalCopyAction::Copied(text)) => {
            assert_eq!(text, "WARN: disk-usage 95% 日志告警");
            let osc = encode_osc52_copy(&text);
            assert!(osc.starts_with("\x1b]52;c;"));
            assert!(osc.ends_with('\x07'));
        }
        other => panic!("expected Copied action, got {other:?}"),
    }
    assert!(screen.copy_mode.is_none());

    // Verify TestBackend renders active search badge in terminal pane title
    let n1 = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1.clone()],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let mut mgr = SessionManager::new();
    let tx_event = mgr.event_sender();
    let (cmd_tx, _rx) = mpsc::unbounded_channel();
    let id = mgr.add_tab(n1, 60, 10, cmd_tx);
    tx_event
        .send(SessionEvent::Output {
            id,
            bytes: b"hello match world\r\n".to_vec(),
        })
        .unwrap();
    mgr.poll_events();
    let tab_screen = &mut mgr.focused_tab_mut().unwrap().screen;
    handle_terminal_copy_or_scroll_key(
        tab_screen,
        KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE),
    );
    for ch in "match".chars() {
        handle_terminal_copy_or_scroll_key(
            tab_screen,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
        );
    }

    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(110, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Search: match"));
}

#[test]
fn test_tui_import_ssh_config_menu_appends_nodes() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let ssh_dir = tmp.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(
        ssh_dir.join("config"),
        "Host existing\n    HostName 10.0.0.1\n\nHost imported-host\n    HostName 10.0.0.99\n    User ops\n",
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.yaml");
    let mut raw_yaml =
        "# Keep top comment\nnodes:\n  - name: existing\n    host: 10.0.0.1\n".to_string();
    std::fs::write(&cfg_path, &raw_yaml).unwrap();
    let mut cfg = ssh_manager::config::model::parse_config_str(&raw_yaml).unwrap();
    let resolved = ssh_manager::config::ResolvedConfig {
        path: cfg_path.clone(),
        read_only: false,
        notes: Vec::new(),
    };

    let mut io_opt = Some(open_import_prompt());
    let mut view = AppView::ImportMenu;
    let mut status = None;

    // Select option 3 (OpenSSH config), leave input blank to default to ~/.ssh/config, press Enter
    handle_import_io_key(
        KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
        &mut io_opt,
        &mut view,
        &resolved,
        tmp.path(),
        &mut raw_yaml,
        &mut cfg,
        &mut status,
    );
    let modified = handle_import_io_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut io_opt,
        &mut view,
        &resolved,
        tmp.path(),
        &mut raw_yaml,
        &mut cfg,
        &mut status,
    );
    assert!(modified);
    assert!(io_opt.is_none());
    assert_eq!(view, AppView::List);
    assert_eq!(cfg.nodes.len(), 2);
    assert_eq!(cfg.nodes[1].name, "imported-host");
    assert_eq!(cfg.nodes[1].user, "ops");
    assert!(raw_yaml.contains("# Keep top comment"));
    assert!(status.unwrap().contains("Imported 1 hosts"));
}

#[test]
fn test_tui_import_refuses_read_only_config() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let ssh_dir = tmp.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(
        ssh_dir.join("config"),
        "Host imported-host\n    HostName 10.0.0.99\n",
    )
    .unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let original = "nodes:\n  - name: existing\n    host: 10.0.0.1\n";
    std::fs::write(&cfg_path, original).unwrap();
    let mut raw_yaml = original.to_string();
    let mut cfg = ssh_manager::config::model::parse_config_str(&raw_yaml).unwrap();
    let resolved = ssh_manager::config::ResolvedConfig {
        path: cfg_path.clone(),
        read_only: true,
        notes: Vec::new(),
    };
    let mut io_opt = Some(open_import_prompt());
    let mut view = AppView::ImportMenu;
    let mut status = None;
    handle_import_io_key(
        KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
        &mut io_opt,
        &mut view,
        &resolved,
        tmp.path(),
        &mut raw_yaml,
        &mut cfg,
        &mut status,
    );
    let modified = handle_import_io_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut io_opt,
        &mut view,
        &resolved,
        tmp.path(),
        &mut raw_yaml,
        &mut cfg,
        &mut status,
    );
    assert!(!modified);
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), original);
    assert_eq!(cfg.nodes.len(), 1);
    assert!(status.unwrap().to_lowercase().contains("read-only"));
}

#[test]
fn test_snippets_modal_loads_custom_and_dispatches_to_tab_and_compose() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(
        tmp.path().join("snippets.yaml"),
        "snippets:\n  - title: \"Nginx 状态\"\n    command: \"systemctl status nginx --no-pager\"\n",
    )
    .unwrap();

    let mut snippets = load_snippets_for_config(&cfg_path);
    assert_eq!(snippets.items[0].title, "Nginx 状态");
    assert!(snippets.items.len() >= 7);

    let n1 = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let n2 = mk_node("web-2", "Prod", "10.0.0.2", "web", None);
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1.clone(), n2.clone()],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let mut mgr = SessionManager::new();
    let (tx1, mut rx1) = mpsc::unbounded_channel();
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    mgr.add_tab(n1, 80, 20, tx1);
    mgr.add_tab(n2, 80, 20, tx2);
    mgr.select_tab(0);

    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(110, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::Snippets,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: None,
        status_level: None,
        total_nodes: 2,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: Some(&snippets),
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Snippets"));
    assert!(rendered.contains("Nginx 状态"));

    let mut view = AppView::Snippets;
    let mut status = None;

    // Enter sends custom snippet only to focused tab 0
    handle_snippets_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert_eq!(view, AppView::List);
    assert_eq!(
        rx1.try_recv().unwrap(),
        SessionCmd::Data(b"systemctl status nginx --no-pager\n".to_vec())
    );
    assert!(rx2.try_recv().is_err());

    // Down + 'b' broadcasts second snippet to all active tabs
    view = AppView::Snippets;
    handle_snippets_key(
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert!(matches!(rx1.try_recv(), Ok(SessionCmd::Data(_))));
    assert!(matches!(rx2.try_recv(), Ok(SessionCmd::Data(_))));

    // Tab populates compose bar for editing
    view = AppView::Snippets;
    handle_snippets_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert_eq!(mgr.focus, WorkspaceFocus::ComposeBar);
    assert_eq!(mgr.compose_input.as_str(), snippets.items[1].command);
}

#[test]
fn test_snippets_interactive_add_and_delete_and_terminal_log_export() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let mut snippets = load_snippets_for_config(&cfg_path);
    let initial_len = snippets.items.len();

    let mut mgr = SessionManager::new();
    let mut view = AppView::Snippets;
    let mut status = None;

    // Open add draft with 'a', type title, Tab to command, type command, Enter to save
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert!(snippets.adding.is_some());
    for ch in "内核版本".chars() {
        handle_snippets_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut snippets,
            &mut view,
            &mut mgr,
            &mut status,
        );
    }
    handle_snippets_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    for ch in "uname -r".chars() {
        handle_snippets_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut snippets,
            &mut view,
            &mut mgr,
            &mut status,
        );
    }
    handle_snippets_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert!(snippets.adding.is_none());
    assert_eq!(snippets.items.len(), initial_len + 1);
    assert_eq!(snippets.items[0].title, "内核版本");
    assert_eq!(snippets.items[0].command, "uname -r");
    assert!(tmp.path().join("snippets.yaml").is_file());

    // Reloading from disk keeps the custom snippet
    let reloaded = load_snippets_for_config(&cfg_path);
    assert_eq!(reloaded.items[0].title, "内核版本");

    // Delete custom snippet with 'd', then try deleting built-in item (protected)
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert_eq!(snippets.items.len(), initial_len);
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert_eq!(snippets.items.len(), initial_len);
    assert!(status.as_deref().unwrap().contains("cannot be deleted"));

    // Terminal scrollback dump & file export (F10 + 'w' in copy mode)
    let mut screen = TermScreen::new(40, 4);
    for i in 1..=8 {
        screen.feed_bytes(format!("log-row-{i:02} 中文\r\n").as_bytes());
    }
    assert_eq!(
        handle_terminal_copy_or_scroll_key(
            &mut screen,
            KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE)
        ),
        Some(TerminalCopyAction::SaveLog)
    );
    screen.enter_copy_mode(false);
    assert_eq!(
        handle_terminal_copy_or_scroll_key(
            &mut screen,
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)
        ),
        Some(TerminalCopyAction::SaveLog)
    );

    let saved = save_terminal_log_in_dir(&screen, "prod/web:1", tmp.path(), 1_700_000_000).unwrap();
    assert!(saved.is_file());
    let log_text = std::fs::read_to_string(&saved).unwrap();
    assert!(log_text.contains("log-row-01 中文"));
    assert!(log_text.contains("log-row-08 中文"));

    // Verify RTT latency rendering in Inspector
    let n1 = mk_node("web-rtt", "Prod", "10.0.0.1", "web", None);
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1],
    };
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    let mut latencies = HashMap::new();
    latencies.insert(1usize, 17u32);
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &statuses);
    let tree_rows = build_tree_rows(&visible, &statuses, &HashSet::new(), SortMode::Group, false);
    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let backend = TestBackend::new(110, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: Some(&latencies),
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let inspector_txt = buffer_text(terminal.backend().buffer());
    assert!(inspector_txt.contains("17ms"));
}

#[test]
fn test_tui_prompter_auth_modal_secret_text_and_tofu() {
    init_i18n();
    let (tx, rx) = std::sync::mpsc::channel();
    let prompter = TuiPrompter { tx };

    // 1. Secret prompt with Ctrl+T reveal toggle + Enter submit
    let worker_secret = std::thread::spawn(move || prompter.prompt_secret("Password: "));
    let req = rx.recv().unwrap();
    let mut active = Some(ActiveAuthPrompt {
        modal: AuthPromptModalState {
            kind: req.kind,
            input: TextInput::default(),
            reveal_secret: false,
        },
        reply: req.reply,
    });
    let mut view = AppView::AuthPrompt;
    for ch in "s3cr3t".chars() {
        handle_auth_prompt_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut active,
            &mut view,
        );
    }
    handle_auth_prompt_key(
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        &mut active,
        &mut view,
    );
    assert!(active.as_ref().unwrap().modal.reveal_secret);

    let cfg = ConfigFile {
        lang: None,
        nodes: Vec::new(),
    };
    let statuses = HashMap::new();
    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let backend = TestBackend::new(90, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view,
        visible: &[],
        tree_rows: &[],
        selected_idx: 0,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 0,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: active.as_ref().map(|a| &a.modal),
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let txt = buffer_text(terminal.backend().buffer());
    assert!(txt.contains("SSH credential input"));
    assert!(txt.contains("s3cr3t"));

    handle_auth_prompt_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut active,
        &mut view,
    );
    assert_eq!(view, AppView::List);
    assert!(active.is_none());
    assert_eq!(worker_secret.join().unwrap().unwrap(), "s3cr3t");

    // 2. TOFU ConfirmHostKey accept & reject
    let (tx2, rx2) = std::sync::mpsc::channel();
    let p2 = TuiPrompter { tx: tx2 };
    let worker_tofu = std::thread::spawn(move || {
        let ok = p2
            .confirm_host_key("10.0.0.5", 22, "ssh-ed25519", "SHA256:abcdef")
            .unwrap();
        let cancel = p2.prompt_text("OTP: ");
        (ok, cancel)
    });

    let r_tofu = rx2.recv().unwrap();
    let mut active_tofu = Some(ActiveAuthPrompt {
        modal: AuthPromptModalState {
            kind: r_tofu.kind,
            input: TextInput::default(),
            reveal_secret: false,
        },
        reply: r_tofu.reply,
    });
    assert!(matches!(
        active_tofu.as_ref().unwrap().modal.kind,
        AuthPromptKind::ConfirmHostKey { .. }
    ));
    handle_auth_prompt_key(
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut active_tofu,
        &mut view,
    );

    let r_otp = rx2.recv().unwrap();
    let mut active_otp = Some(ActiveAuthPrompt {
        modal: AuthPromptModalState {
            kind: r_otp.kind,
            input: TextInput::default(),
            reveal_secret: false,
        },
        reply: r_otp.reply,
    });
    handle_auth_prompt_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut active_otp,
        &mut view,
    );

    let (ok, cancel_res) = worker_tofu.join().unwrap();
    assert!(ok);
    assert!(cancel_res.is_err());
}

#[tokio::test]
async fn test_connecting_tab_render_and_cancel_abort() {
    init_i18n();
    let mut mgr = SessionManager::new();
    let n1 = mk_node("bastion-1", "Infra", "10.0.0.10", "", None);
    let task = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    });
    let abort = task.abort_handle();
    let id = mgr.allocate_id();
    mgr.add_connecting_tab(id, n1.clone(), 60, 12, abort);
    assert!(mgr.has_connecting_tabs());
    assert_eq!(mgr.tabs[0].status, TabStatus::Connecting);

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("tokyo-night").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(110, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let screen_txt = buffer_text(terminal.backend().buffer());
    assert!(screen_txt.contains("Connecting to bastion-1"));

    // Closing tab while Connecting aborts the background connection task
    assert_eq!(mgr.close_focused_tab().as_deref(), Some("bastion-1"));
    assert!(!mgr.has_connecting_tabs());
    let joined = task.await.unwrap_err();
    assert!(joined.is_cancelled());
}

#[test]
fn test_mouse_hit_testing_sidebar_tabs_split_and_drag_select() {
    init_i18n();
    let nodes = vec![
        mk_node("web-1", "prod", "10.0.0.1", "", None),
        mk_node("db-1", "prod", "10.0.0.2", "", None),
    ];
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &HashMap::new());
    let collapsed = HashSet::new();
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &collapsed,
        SortMode::Group,
        false,
    );

    let mut mgr = SessionManager::new();
    let (cmd_tx1, _rx1) = mpsc::unbounded_channel::<SessionCmd>();
    let (cmd_tx2, _rx2) = mpsc::unbounded_channel::<SessionCmd>();
    // Screen inner height matches primary_pane inner height (23 - 2 = 21) for 120x30 terminal
    mgr.add_tab(nodes[0].clone(), 38, 21, cmd_tx1);
    mgr.add_tab(nodes[1].clone(), 38, 21, cmd_tx2);
    mgr.split_mode = SplitMode::Horizontal;
    mgr.active_tab = 0;
    mgr.secondary_tab = 1;
    mgr.active_pane = SplitPane::Primary;

    // Seed terminal content and scrollback in Tab 1
    let mut seed = String::new();
    for i in 0..30 {
        seed.push_str(&format!("line-{i:02} hello_mouse_copy\r\n"));
    }
    seed.push_str("copy_me_here");
    mgr.tabs[0].screen.feed_bytes(seed.as_bytes());

    let mut list_state = ListUiState::default();
    let mut mouse_state = MouseInteractionState::default();
    let mut status_msg = None;

    let layout = compute_workspace_layout(Rect::new(0, 0, 120, 30), true, 34, Some(&mgr));
    let sb_inner = layout.sidebar_inner.expect("sidebar_inner present");

    // Single click on row 2 (second node, db-1) selects index 2
    let act1 = handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sb_inner.x + 1,
            row: sb_inner.y + 2,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert_eq!(act1, MouseAction::None);
    assert_eq!(list_state.selected_idx, 2);

    // Quick second click on the same row triggers ConnectSelected
    let act2 = handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sb_inner.x + 1,
            row: sb_inner.y + 2,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert_eq!(act2, MouseAction::ConnectSelected);

    // Wheel up/down on sidebar moves selection
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: sb_inner.x + 1,
            row: sb_inner.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert_eq!(list_state.selected_idx, 1);

    // Click Tab 2 hitbox switches active_tab to 1
    let tab2_box = layout
        .tab_hitboxes
        .iter()
        .find(|&&(_, _, t)| t == Some(1))
        .expect("tab 2 hitbox present");
    let tb = layout.tab_bar.expect("tab bar present");
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tab2_box.0 + 1,
            row: tb.y,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert_eq!(mgr.active_tab, 1);

    // Switch back to Tab 0 for primary drag-copy test, and test clicking secondary pane
    mgr.select_tab(0);
    let sec_pane = layout.secondary_pane.expect("secondary pane present");
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sec_pane.x + 2,
            row: sec_pane.y + 2,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert_eq!(mgr.active_pane, SplitPane::Secondary);

    // Wheel scroll up in primary pane scrolls terminal viewport
    let pri_pane = layout.primary_pane.expect("primary pane present");
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: pri_pane.x + 1,
            row: pri_pane.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert!(mgr.tabs[0].screen.view_offset() > 0);
    mgr.tabs[0].screen.reset_view_scroll();

    // Left-drag inside primary pane copies selected text
    let row_y = pri_pane.y + pri_pane.height - 2; // bottom line where "copy_me_here" was printed
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: pri_pane.x + 1,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: pri_pane.x + 12,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    let copied = handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: pri_pane.x + 12,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert!(
        matches!(&copied, MouseAction::Copied(s) if s.contains("copy_me")),
        "expected copied text, got {copied:?}"
    );

    // Middle click on Tab 2 hitbox closes Tab 2
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Middle),
            column: tab2_box.0 + 1,
            row: tb.y,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status_msg,
    );
    assert_eq!(mgr.tabs.len(), 1);
    assert!(status_msg
        .as_deref()
        .is_some_and(|m| m.contains("Closed tab: db-1")));
}

#[test]
fn test_status_toast_levels_and_active_tab_badge_rendering() {
    init_i18n();
    assert_eq!(
        StatusToast::infer("Connection failed: timeout").level,
        ToastLevel::Error
    );
    assert_eq!(
        StatusToast::infer("please select node first").level,
        ToastLevel::Warn
    );
    assert_eq!(
        StatusToast::infer("copied 12 characters").level,
        ToastLevel::Success
    );
    assert_eq!(
        StatusToast::infer("View layout: Horizontal split").level,
        ToastLevel::Info
    );

    let nodes = vec![mk_node("web-1", "prod", "10.0.0.1", "", None)];
    let cfg = ConfigFile {
        lang: None,
        nodes: nodes.clone(),
    };
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &HashMap::new());
    let collapsed = HashSet::new();
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &collapsed,
        SortMode::Group,
        false,
    );
    let mut mgr = SessionManager::new();
    let (cmd_tx, _rx) = mpsc::unbounded_channel::<SessionCmd>();
    mgr.add_tab(nodes[0].clone(), 60, 20, cmd_tx);

    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(120, 30);
    let mut terminal = Terminal::new(backend).unwrap();

    let ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: Some("Connection failed: auth rejected"),
        status_level: Some(ToastLevel::Error),
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let txt = buffer_text(terminal.backend().buffer());
    assert!(
        txt.contains("[T1]"),
        "expected [T1] badge in sidebar:\n{txt}"
    );
    assert!(
        txt.contains("✗ Connection failed: auth rejected"),
        "expected error toast icon in footer:\n{txt}"
    );
}

#[test]
fn test_shift_enter_connect_new_tab_command() {
    init_i18n();
    let mut list_state = ListUiState {
        selected_idx: 1,
        ..ListUiState::default()
    };
    assert!(list_state.mouse_enabled);

    let nodes = vec![mk_node("web-1", "prod", "10.0.0.1", "", None)];
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let (cmd, _) = handle_list_key_event(
        &mut list_state,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        &tree_rows,
    );
    assert!(matches!(cmd, ListCommand::ConnectNewTabSelected));

    let mut mgr = SessionManager::new();
    let mut status = None;
    let handled = handle_workspace_global_key(
        KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT),
        &mut list_state,
        &mut mgr,
        &mut status,
    );
    assert!(handled);
    assert!(!list_state.mouse_enabled);
    assert!(status.as_deref().is_some_and(|s| s.contains("Alt+M")));
}

#[test]
fn test_plain_shortcuts_yield_to_active_input_contexts() {
    init_i18n();
    let plain_g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
    let plain_comma = KeyEvent::new(KeyCode::Char(','), KeyModifiers::NONE);

    let mut list_state = ListUiState::default();
    let mut mgr = SessionManager::new();

    // Sidebar focus, no search: plain-character shortcuts still fire
    assert_eq!(
        list_view_plain_shortcut(plain_g, &list_state, &mgr),
        Some(ListPlainShortcut::FocusExistingTab)
    );
    assert_eq!(
        list_view_plain_shortcut(plain_comma, &list_state, &mgr),
        Some(ListPlainShortcut::OpenConfigMenu)
    );

    // Modifier chords are never consumed here (Alt+`,` must keep resizing the sidebar)
    assert_eq!(
        list_view_plain_shortcut(
            KeyEvent::new(KeyCode::Char(','), KeyModifiers::ALT),
            &list_state,
            &mgr
        ),
        None
    );
    assert_eq!(
        list_view_plain_shortcut(
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
            &list_state,
            &mgr
        ),
        None
    );

    // Search box active: g and , must reach the filter input
    list_state.searching = true;
    assert_eq!(list_view_plain_shortcut(plain_g, &list_state, &mgr), None);
    assert_eq!(
        list_view_plain_shortcut(plain_comma, &list_state, &mgr),
        None
    );
    list_state.searching = false;

    // Compose bar focused: g and , must reach the broadcast input
    mgr.focus = WorkspaceFocus::ComposeBar;
    assert_eq!(list_view_plain_shortcut(plain_g, &list_state, &mgr), None);
    assert_eq!(
        list_view_plain_shortcut(plain_comma, &list_state, &mgr),
        None
    );

    // Terminal with a tab: g and , must be forwarded to the SSH session
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel::<SessionCmd>();
    mgr.add_tab(
        mk_node("web-1", "Prod", "10.0.0.1", "", None),
        60,
        20,
        cmd_tx,
    );
    mgr.show_inspector = false;
    mgr.focus = WorkspaceFocus::Terminal;
    assert_eq!(list_view_plain_shortcut(plain_g, &list_state, &mgr), None);
    assert_eq!(
        list_view_plain_shortcut(plain_comma, &list_state, &mgr),
        None
    );
}

#[test]
fn test_command_palette_filter_and_dispatch() {
    init_i18n();
    let mut state = CommandPaletteState::new();
    let total = state.items.len();
    assert_eq!(state.filtered_indices().len(), total);

    let mut view = AppView::CommandPalette;
    for ch in ['s', 'w', 'a', 'p'] {
        let act = handle_command_palette_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut state,
            &mut view,
        );
        assert!(act.is_none());
    }
    let filtered = state.filtered_indices();
    assert_eq!(filtered.len(), 1);
    assert_eq!(
        state.items[filtered[0]].action,
        PaletteAction::SwapSplitPanes
    );

    // Render modal cleanly
    let nodes = vec![mk_node("web-1", "prod", "10.0.0.1", "", None)];
    let cfg = ConfigFile {
        lang: None,
        nodes: nodes.clone(),
    };
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(110, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::CommandPalette,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: Some(&state),
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let txt = buffer_text(terminal.backend().buffer());
    assert!(
        txt.contains("Command Panel"),
        "expected command palette modal:\n{txt}"
    );
    assert!(
        txt.contains("Alt+X"),
        "expected SwapSplitPanes shortcut:\n{txt}"
    );

    // Enter executes SwapSplitPanes and closes modal
    let chosen = handle_command_palette_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut state,
        &mut view,
    );
    assert_eq!(chosen, Some(PaletteAction::SwapSplitPanes));
    assert_eq!(view, AppView::List);

    // Clear query, test Ctrl+N / Ctrl+P navigation and Esc close
    state.input.clear();
    view = AppView::CommandPalette;
    handle_command_palette_key(
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        &mut state,
        &mut view,
    );
    assert_eq!(state.cursor, 1);
    handle_command_palette_key(
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
        &mut state,
        &mut view,
    );
    assert_eq!(state.cursor, 0);
    let cancelled = handle_command_palette_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut state,
        &mut view,
    );
    assert_eq!(cancelled, None);
    assert_eq!(view, AppView::List);
}

#[test]
fn test_form_stream_editing_reveal_pass_and_candidate_cycling() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let ssh_dir = tmp.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(ssh_dir.join("id_custom"), b"PRIVATE").unwrap();
    std::fs::write(ssh_dir.join("id_custom.pub"), b"PUBLIC").unwrap();
    std::fs::write(ssh_dir.join("known_hosts"), b"HOSTS").unwrap();

    let n1 = mk_node("bastion", "Infra", "10.0.0.10", "", None);
    let n2 = mk_node("web-1", "Prod", "10.0.0.11", "", Some("bastion"));
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1, n2],
    };

    let key_candidates = collect_form_candidates(&cfg, tmp.path(), FormField::Keypath);
    assert!(key_candidates.contains(&"~/.ssh/id_custom".to_string()));
    assert!(!key_candidates.iter().any(|k| k.ends_with(".pub")));
    assert!(!key_candidates.iter().any(|k| k.contains("known_hosts")));

    let mut form = NodeFormState::new_add();
    assert!(!form.editing);

    // Direct typing enters edit mode on Name without pressing Enter first
    handle_form_input_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &mut form,
        &cfg,
        tmp.path(),
    );
    assert!(form.editing);
    assert_eq!(form.get_field(FormField::Name), "a");

    // Down arrow while editing commits and moves to Group
    handle_form_input_key(
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &mut form,
        &cfg,
        tmp.path(),
    );
    assert!(!form.editing);
    assert_eq!(form.active_field(), FormField::Group);

    // Right arrow on Group cycles candidate groups
    handle_form_input_key(
        KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        &mut form,
        &cfg,
        tmp.path(),
    );
    assert!(matches!(
        form.get_field(FormField::Group),
        "" | "Infra" | "Prod"
    ));

    // Jump to Keypath and cycle candidates
    form.focused = NodeFormState::field_index(FormField::Keypath);
    handle_form_input_key(
        KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        &mut form,
        &cfg,
        tmp.path(),
    );
    assert!(!form.get_field(FormField::Keypath).is_empty());

    // Password reveal toggle (Ctrl+T) and rendering check
    form.focused = NodeFormState::field_index(FormField::Pass);
    for ch in "mysecret".chars() {
        handle_form_input_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut form,
            &cfg,
            tmp.path(),
        );
    }
    assert!(!form.reveal_pass);

    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(100, 26);
    let mut terminal = Terminal::new(backend).unwrap();

    {
        let ctx_hidden = RenderContext {
            view: AppView::Form,
            visible: &visible,
            tree_rows: &tree_rows,
            selected_idx: 1,
            scroll_offset: 0,
            sidebar_visible: true,
            sidebar_width_pct: 34,
            filter_key: "",
            filter_cursor: 0,
            group_filter: None,
            searching: false,
            delete_mode: false,
            sort_mode: SortMode::Group,
            theme: &theme,
            statuses: &statuses,
            history: &[],
            history_cursor: 0,
            now_ts: 1_700_000_000,
            theme_cursor: 0,
            form: Some(&form),
            io_prompt: None,
            sessions: None,
            status_message: None,
            status_level: None,
            total_nodes: 2,
            config_path: "~/.config/ssh-manager/config.yaml",
            cfg: &cfg,
            connecting: None,
            auth_prompt: None,
            snippets: None,
            palette: None,
            sftp: None,
            latencies: None,
            tunnels: None,
            config_menu: None,
        };
        terminal.draw(|f| render_app(f, &ctx_hidden)).unwrap();
    }
    let hidden_txt = buffer_text(terminal.backend().buffer());
    assert!(hidden_txt.contains("••••••••"));
    assert!(!hidden_txt.contains("mysecret"));

    handle_form_input_key(
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        &mut form,
        &cfg,
        tmp.path(),
    );
    assert!(form.reveal_pass);
    let ctx_shown = RenderContext {
        view: AppView::Form,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: Some(&form),
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 2,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx_shown)).unwrap();
    let shown_txt = buffer_text(terminal.backend().buffer());
    assert!(shown_txt.contains("mysecret"));
}

#[test]
fn test_snippets_search_filter_and_text_input_editing() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let mut snippets = load_snippets_for_config(&cfg_path);
    assert!(snippets.items.len() >= 3);

    let mut mgr = SessionManager::new();
    let (tx1, mut rx1) = mpsc::unbounded_channel();
    mgr.add_tab(mk_node("web-1", "Prod", "10.0.0.1", "", None), 80, 24, tx1);

    let mut view = AppView::Snippets;
    let mut status = None;

    // Enter '/' search mode and filter for systemd/journalctl or disk command ("df")
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert!(snippets.searching);
    for ch in ['j', 'o', 'u', 'r', 'n', 'a', 'l'] {
        handle_snippets_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut snippets,
            &mut view,
            &mut mgr,
            &mut status,
        );
    }
    let filtered = snippets.filtered_indices();
    assert!(!filtered.is_empty());
    let expected_cmd = snippets.items[filtered[0]].command.clone();
    assert!(expected_cmd.contains("journal"));

    // Exit search locking filter, then Esc clears filter before closing modal
    handle_snippets_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert!(!snippets.searching);
    assert_eq!(view, AppView::Snippets);

    handle_snippets_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert!(snippets.filter.is_empty());
    assert_eq!(view, AppView::Snippets);

    // Search again and Enter to send the filtered snippet command
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    for ch in ['j', 'o', 'u', 'r', 'n', 'a', 'l'] {
        handle_snippets_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut snippets,
            &mut view,
            &mut mgr,
            &mut status,
        );
    }
    handle_snippets_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    handle_snippets_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    assert_eq!(view, AppView::List);
    assert_eq!(
        rx1.try_recv().unwrap(),
        SessionCmd::Data(format!("{expected_cmd}\n").into_bytes())
    );

    // Draft add supports TextInput cursor editing (Left + insert in middle)
    view = AppView::Snippets;
    handle_snippets_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &mut snippets,
        &mut view,
        &mut mgr,
        &mut status,
    );
    for key in [
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE),
    ] {
        handle_snippets_key(key, &mut snippets, &mut view, &mut mgr, &mut status);
    }
    assert_eq!(snippets.adding.as_ref().unwrap().title.as_str(), "aXb");
}

#[test]
fn test_sidebar_width_resize_and_split_pane_swap() {
    init_i18n();
    let mut list_state = ListUiState::default();
    assert_eq!(list_state.sidebar_width_pct, 34);

    let mut mgr = SessionManager::new();
    let mut status = None;

    // Swapping in Single mode returns a helpful message
    assert!(handle_workspace_global_key(
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
        &mut list_state,
        &mut mgr,
        &mut status,
    ));
    assert!(status
        .as_deref()
        .is_some_and(|s| s.contains("Not currently in split mode")));

    // Add 2 tabs & enable Horizontal split, then Alt+X swaps primary and secondary
    let (tx1, _rx1) = mpsc::unbounded_channel();
    let (tx2, _rx2) = mpsc::unbounded_channel();
    mgr.add_tab(mk_node("n1", "Prod", "10.0.0.1", "", None), 40, 20, tx1);
    mgr.add_tab(mk_node("n2", "Prod", "10.0.0.2", "", None), 40, 20, tx2);
    mgr.cycle_split_mode().unwrap();
    assert_eq!(mgr.active_tab, 1);
    assert_eq!(mgr.secondary_tab, 0);

    assert!(handle_workspace_global_key(
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
        &mut list_state,
        &mut mgr,
        &mut status,
    ));
    assert_eq!(mgr.active_tab, 0);
    assert_eq!(mgr.secondary_tab, 1);

    // Alt+=/Alt+- (and Alt+[/Alt+]) widen/narrow sidebar within 15..=65, removing ultrawide 56-col cap
    let area = Rect::new(0, 0, 120, 30);
    let ((base_cols, _), _) = compute_terminal_pane_sizes(area, true, 34, mgr.split_mode, 2);
    for _ in 0..15 {
        handle_workspace_global_key(
            KeyEvent::new(KeyCode::Char('='), KeyModifiers::ALT),
            &mut list_state,
            &mut mgr,
            &mut status,
        );
    }
    assert_eq!(list_state.sidebar_width_pct, SIDEBAR_WIDTH_MAX_PCT);
    let ((wide_cols, _), _) =
        compute_terminal_pane_sizes(area, true, SIDEBAR_WIDTH_MAX_PCT, mgr.split_mode, 2);
    let wide_layout = compute_workspace_layout(area, true, SIDEBAR_WIDTH_MAX_PCT, Some(&mgr));
    assert_eq!(
        wide_layout.primary_pane.unwrap().width.saturating_sub(2),
        wide_cols
    );
    assert!(wide_cols < base_cols);

    // Ultrawide terminal scales cleanly past the old 56-column cap
    let ultrawide = Rect::new(0, 0, 200, 30);
    assert_eq!(compute_sidebar_width(200, 55), 110);
    let uw_layout = compute_workspace_layout(ultrawide, true, 55, Some(&mgr));
    assert_eq!(uw_layout.sidebar.unwrap().width, 110);

    for _ in 0..25 {
        handle_workspace_global_key(
            KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT),
            &mut list_state,
            &mut mgr,
            &mut status,
        );
    }
    assert_eq!(list_state.sidebar_width_pct, SIDEBAR_WIDTH_MIN_PCT);

    // Single-key '<' / '>' / '0' in Sidebar list view
    let empty_rows: Vec<TreeRow> = Vec::new();
    handle_list_key_event(
        &mut list_state,
        KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE),
        &empty_rows,
    );
    assert_eq!(list_state.sidebar_width_pct, SIDEBAR_WIDTH_MIN_PCT + 3);
    handle_list_key_event(
        &mut list_state,
        KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE),
        &empty_rows,
    );
    assert_eq!(list_state.sidebar_width_pct, SIDEBAR_WIDTH_DEFAULT_PCT);

    // Mouse left-drag on vertical divider resizes sidebar smoothly
    let sb = wide_layout.sidebar.unwrap();
    let mut mouse_state = MouseInteractionState::default();
    let divider_col = sb.x + sb.width - 1;
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: divider_col,
            row: sb.y + 3,
            modifiers: KeyModifiers::NONE,
        },
        &wide_layout,
        &mut list_state,
        &mut mgr,
        &empty_rows,
        &mut mouse_state,
        &mut status,
    );
    assert!(mouse_state.resizing_sidebar);
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 59,
            row: sb.y + 3,
            modifiers: KeyModifiers::NONE,
        },
        &wide_layout,
        &mut list_state,
        &mut mgr,
        &empty_rows,
        &mut mouse_state,
        &mut status,
    );
    assert_eq!(list_state.sidebar_width_pct, 50);
    handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 59,
            row: sb.y + 3,
            modifiers: KeyModifiers::NONE,
        },
        &wide_layout,
        &mut list_state,
        &mut mgr,
        &empty_rows,
        &mut mouse_state,
        &mut status,
    );
    assert!(!mouse_state.resizing_sidebar);

    // Persistence round-trip
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    assert_eq!(load_sidebar_width_pct(&cfg_path), SIDEBAR_WIDTH_DEFAULT_PCT);
    save_sidebar_width_pct(&cfg_path, 48).unwrap();
    assert_eq!(load_sidebar_width_pct(&cfg_path), 48);
    save_sidebar_width_pct(&cfg_path, 99).unwrap();
    assert_eq!(load_sidebar_width_pct(&cfg_path), SIDEBAR_WIDTH_MAX_PCT);
}

#[test]
fn test_sftp_modal_local_navigation_filter_selection_and_rendering() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("alpha_dir")).unwrap();
    fs::write(tmp.path().join("beta.txt"), b"hello").unwrap();
    fs::write(tmp.path().join(".hidden_rc"), b"secret").unwrap();

    let node = mk_node("app-1", "Prod", "10.0.0.1", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), true);
    sftp.connecting = false;
    sftp.remote_cwd = "/var/www".to_string();
    sftp.remote_entries = vec![ssh_manager::tui::sftp::FileItem {
        name: "index.html".to_string(),
        is_dir: false,
        is_symlink: false,
        size: 1024,
        permissions: 0o644,
    }];

    // Hidden files excluded by default; '.' toggles visibility
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 2);
    assert_eq!(sftp.visible_entries(SftpPane::Local)[0].name, "alpha_dir");

    let mut view = AppView::Sftp;
    let mut status = None;
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(sftp.filter_state(SftpPane::Local).show_hidden);
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 3);

    // Filter with '/'
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    handle_sftp_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 1);
    assert_eq!(sftp.visible_entries(SftpPane::Local)[0].name, "beta.txt");

    // Space multi-select
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(sftp.local_selected.contains("beta.txt"));

    // First Esc clears filter without closing modal
    handle_sftp_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(sftp.filter_state(SftpPane::Local).filter.is_empty());
    assert_eq!(view, AppView::Sftp);

    // Render dual-pane SFTP modal
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(120, 32);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::Sftp,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: Some(&sftp),
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let txt = buffer_text(terminal.backend().buffer());
    assert!(txt.contains("SFTP File Manager"), "missing title:\n{txt}");
    assert!(
        txt.contains("Reused session"),
        "missing session reuse tag:\n{txt}"
    );
    assert!(txt.contains("beta.txt"), "missing local item:\n{txt}");
    assert!(txt.contains("index.html"), "missing remote item:\n{txt}");
}

/// Platform-independent regression guard: macOS TMPDIR can be 59+ chars
/// (/var/folders/xx/T/.tmpXXX), if header doesn't do width budgeting,
/// "Reused session" tag will all be cropped. Simulating macOS long path on Linux.
#[test]
fn test_sftp_pane_filters_and_hidden_state_are_independent() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("beta.txt"), b"hello").unwrap();
    fs::write(tmp.path().join(".hidden_rc"), b"secret").unwrap();
    let node = mk_node("pane-filter", "Prod", "10.0.0.9", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), false);
    sftp.connecting = false;
    sftp.remote_cwd = "/srv".to_string();
    sftp.remote_entries = vec![
        ssh_manager::tui::sftp::FileItem {
            name: ".hidden_remote".to_string(),
            is_dir: false,
            is_symlink: false,
            size: 1,
            permissions: 0o600,
        },
        ssh_manager::tui::sftp::FileItem {
            name: "app.log".to_string(),
            is_dir: false,
            is_symlink: false,
            size: 2,
            permissions: 0o644,
        },
        ssh_manager::tui::sftp::FileItem {
            name: "notes.txt".to_string(),
            is_dir: false,
            is_symlink: false,
            size: 3,
            permissions: 0o644,
        },
    ];

    let mut view = AppView::Sftp;
    let mut status = None;
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 1);
    assert_eq!(sftp.visible_entries(SftpPane::Remote).len(), 2);

    // Toggling hidden files on Local must not affect Remote.
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 2);
    assert_eq!(sftp.visible_entries(SftpPane::Remote).len(), 2);
    assert!(sftp.filter_state(SftpPane::Local).show_hidden);
    assert!(!sftp.filter_state(SftpPane::Remote).show_hidden);

    // Filter on Remote must not filter Local.
    handle_sftp_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.focus, SftpPane::Remote);
    for code in [
        KeyCode::Char('/'),
        KeyCode::Char('l'),
        KeyCode::Char('o'),
        KeyCode::Char('g'),
        KeyCode::Enter,
    ] {
        handle_sftp_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            &mut sftp,
            &mut view,
            &mut status,
        );
    }
    assert_eq!(sftp.visible_entries(SftpPane::Remote).len(), 1);
    assert_eq!(sftp.visible_entries(SftpPane::Remote)[0].name, "app.log");
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 2);
    assert!(sftp.filter_state(SftpPane::Local).filter.is_empty());
    assert_eq!(sftp.filter_state(SftpPane::Remote).filter.as_str(), "log");

    // A separate Local filter keeps the Remote filter intact.
    handle_sftp_key(
        KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    for code in [
        KeyCode::Char('/'),
        KeyCode::Char('b'),
        KeyCode::Char('e'),
        KeyCode::Char('t'),
        KeyCode::Char('a'),
        KeyCode::Enter,
    ] {
        handle_sftp_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            &mut sftp,
            &mut view,
            &mut status,
        );
    }
    assert_eq!(sftp.visible_entries(SftpPane::Local).len(), 1);
    assert_eq!(sftp.visible_entries(SftpPane::Local)[0].name, "beta.txt");
    assert_eq!(sftp.visible_entries(SftpPane::Remote).len(), 1);
    assert_eq!(sftp.visible_entries(SftpPane::Remote)[0].name, "app.log");
    assert_eq!(sftp.filter_state(SftpPane::Local).filter.as_str(), "beta");
    assert_eq!(sftp.filter_state(SftpPane::Remote).filter.as_str(), "log");
}

#[test]
fn test_sftp_header_keeps_status_and_reuse_tag_with_long_local_path() {
    init_i18n();
    // Synthetic path matching the temp dir length actually observed on macOS runner.
    let long_local = "/var/folders/jn/h2s6tv791h76hrvb66f711gm0000gn/T/.tmpVmL5up";
    assert!(long_local.len() > 55);

    let node = mk_node("app-1", "Prod", "10.0.0.1", "", None);
    let mut sftp = SftpModalState::new_offline(&node, std::path::PathBuf::from(long_local), true);
    sftp.connecting = false;
    sftp.local_dir = std::path::PathBuf::from(long_local);
    sftp.local_entries = vec![
        ssh_manager::tui::sftp::FileItem {
            name: "alpha_dir".to_string(),
            is_dir: true,
            is_symlink: false,
            size: 4096,
            permissions: 0o755,
        },
        ssh_manager::tui::sftp::FileItem {
            name: "beta.txt".to_string(),
            is_dir: false,
            is_symlink: false,
            size: 5,
            permissions: 0o644,
        },
    ];
    sftp.remote_cwd = "/var/www".to_string();
    sftp.remote_entries = vec![ssh_manager::tui::sftp::FileItem {
        name: "index.html".to_string(),
        is_dir: false,
        is_symlink: false,
        size: 1024,
        permissions: 0o644,
    }];

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(120, 32);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::Sftp,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: Some(&sftp),
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let txt = buffer_text(terminal.backend().buffer());
    assert!(txt.contains("SFTP File Manager"), "missing title:\n{txt}");
    assert!(
        txt.contains("Reused session"),
        "reuse tag must survive a long local path:\n{txt}"
    );
    assert!(
        txt.contains("Ready"),
        "status must survive a long path:\n{txt}"
    );
    assert!(
        txt.contains("beta.txt"),
        "local entries must survive a long path:\n{txt}"
    );
    assert!(
        txt.contains("index.html"),
        "remote entries must survive a long path:\n{txt}"
    );
    // Header layout must not overflow viewport: count display width per line, no line shall exceed 120 columns.
    let buf = terminal.backend().buffer();
    let area = buf.area;
    for y in 0..area.height {
        let mut w = 0usize;
        let mut line = String::new();
        let mut skip_next = false;
        for x in 0..area.width {
            if skip_next {
                skip_next = false;
                continue;
            }
            let sym = buf[(x, y)].symbol();
            let cw = unicode_width::UnicodeWidthStr::width(sym);
            w += cw;
            line.push_str(sym);
            if cw >= 2 {
                skip_next = true;
            }
        }
        assert!(w <= area.width as usize, "row {y} overflows: {w}\n{line}");
    }
}

#[test]
fn test_sftp_modal_prompts_mkdir_rename_chmod_delete_and_transfer_commands() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let node = mk_node("app-1", "Prod", "10.0.0.1", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), false);
    sftp.connecting = false;
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    sftp.cmd_tx = Some(cmd_tx);
    sftp.remote_cwd = "/srv".to_string();
    sftp.remote_entries = vec![ssh_manager::tui::sftp::FileItem {
        name: "app.bin".to_string(),
        is_dir: false,
        is_symlink: false,
        size: 512,
        permissions: 0o644,
    }];

    let mut view = AppView::Sftp;
    let mut status = None;

    // Local mkdir via prompt
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        sftp.prompt.as_ref().map(|p| &p.mode),
        Some(SftpPromptMode::Mkdir)
    ));
    for ch in "newdir".chars() {
        handle_sftp_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut sftp,
            &mut view,
            &mut status,
        );
    }
    handle_sftp_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(tmp.path().join("newdir").is_dir());

    // Switch to remote pane, chmod 755, then trigger download
    handle_sftp_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.focus, SftpPane::Remote);
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        sftp.prompt.as_ref().map(|p| &p.mode),
        Some(SftpPromptMode::Chmod { .. })
    ));
    sftp.prompt.as_mut().unwrap().input.set("755");
    handle_sftp_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        ssh_manager::tui::sftp::SftpWorkerCmd::ChmodRemote { mode: 0o755, .. }
    ));

    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        ssh_manager::tui::sftp::SftpWorkerCmd::Download { .. }
    ));
}

#[test]
fn test_tui_footer_and_inspector_shortcut_hints() {
    init_i18n();
    let node = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(120, 30);
    let mut terminal = Terminal::new(backend).unwrap();

    // 1. Sidebar focus: Inspector & Footer both surface SFTP (Alt+F) and Command Palette (Ctrl+P)
    let sidebar_ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 1,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &sidebar_ctx)).unwrap();
    let sidebar_txt = buffer_text(terminal.backend().buffer());
    assert!(
        sidebar_txt.contains("Alt+F"),
        "missing Alt+F:\n{sidebar_txt}"
    );
    assert!(sidebar_txt.contains("SFTP"), "missing SFTP:\n{sidebar_txt}");
    assert!(
        sidebar_txt.contains("Ctrl+P"),
        "missing Ctrl+P:\n{sidebar_txt}"
    );

    // 2. Terminal focus: Footer shows Alt+F/F11 SFTP and Alt+K Command Palette
    let mut mgr = SessionManager::new();
    let (tx, _rx) = mpsc::unbounded_channel();
    mgr.add_tab(node, 60, 20, tx);
    let term_ctx = RenderContext {
        sessions: Some(&mgr),
        ..sidebar_ctx
    };
    terminal.draw(|f| render_app(f, &term_ctx)).unwrap();
    let term_txt = buffer_text(terminal.backend().buffer());
    assert!(
        term_txt.contains("Alt+F/F11"),
        "missing Alt+F/F11:\n{term_txt}"
    );
    assert!(
        term_txt.contains("SFTP"),
        "missing SFTP in term footer:\n{term_txt}"
    );
    assert!(term_txt.contains("Alt+K"), "missing Alt+K:\n{term_txt}");
}

#[tokio::test]
async fn test_session_reconnect_preserves_scrollback_and_auto_backoff() {
    init_i18n();
    let mut mgr = SessionManager::new();
    let node = mk_node("web-1", "Prod", "10.0.0.1", "web", None);
    let (tx, _rx) = mpsc::unbounded_channel();
    let id = mgr.add_tab(node.clone(), 80, 24, tx);

    let ev_tx = mgr.event_sender();
    ev_tx
        .send(ssh_manager::tui::session::SessionEvent::Output {
            id,
            bytes: b"prior-output-line\r\n".to_vec(),
        })
        .unwrap();
    mgr.poll_events();

    assert!(mgr.tabs[0]
        .screen
        .dump_all_text()
        .contains("prior-output-line"));

    let toggled = mgr.toggle_focused_auto_reconnect().unwrap();
    assert_eq!(toggled, ("web-1".to_string(), true));

    // Simulate abrupt connection error -> schedules 2s backoff
    assert!(mgr.mark_tab_error(id, "broken pipe".to_string()));
    assert!(matches!(mgr.tabs[0].status, TabStatus::Error(_)));
    let scheduled_at = mgr.tabs[0].next_reconnect_at.expect("backoff scheduled");

    // Not due yet immediately, but due once scheduled_at is reached
    assert!(mgr
        .due_reconnect_tabs(scheduled_at - std::time::Duration::from_millis(50))
        .is_empty());
    let due = mgr.due_reconnect_tabs(scheduled_at);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].0, id);
    assert_eq!(mgr.tabs[0].reconnect_attempts, 1);

    // Begin in-place reconnect preserving scrollback
    let task = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    });
    assert!(mgr.begin_reconnect_tab(id, task.abort_handle()));
    assert_eq!(mgr.tabs[0].status, TabStatus::Connecting);
    let dump = mgr.tabs[0].screen.dump_all_text();
    assert!(dump.contains("prior-output-line"));
    assert!(dump.contains("Reconnecting"));

    let (tx2, _rx2) = mpsc::unbounded_channel();
    assert!(mgr.attach_established_tab(id, tx2, None, None, (80, 24)));
    assert_eq!(mgr.tabs[0].status, TabStatus::Active);
    assert_eq!(mgr.tabs[0].reconnect_attempts, 0);
    assert!(mgr.tabs[0].screen.dump_all_text().contains("Reconnected"));
    task.abort();
}

#[test]
fn test_terminal_configurable_scrollback_and_resize_reflow() {
    init_i18n();
    let mut small = TermScreen::new_with_scrollback(10, 3, 2);
    for i in 1..=6 {
        small.feed_bytes(format!("line{i}\r\n").as_bytes());
    }
    let dump_small = small.dump_all_text();
    assert!(!dump_small.contains("line1"));
    assert!(dump_small.contains("line6"));

    // Soft-wrapped ASCII + CJK reflows when widened/narrowed while hard newlines stay split
    let mut term = TermScreen::new_with_scrollback(10, 4, 200);
    term.feed_bytes(b"hello world!!xyz\r\n");
    term.feed_bytes("第二行中文内容测试".as_bytes());
    let wide = term.visible_text();
    assert!(wide.contains("hello worl"));
    assert!(wide.contains("内容"));

    // Widen to 30 columns: soft-wrapped lines unwrap back onto single lines; hard newline stays separate
    term.resize(30, 6);
    let unwrapped = term.visible_text();
    let lines: Vec<&str> = unwrapped.lines().collect();
    assert!(lines[0].contains("hello world!!xyz"), "lines: {lines:?}");
    assert!(
        lines.iter().any(|l| l.contains("第二行中文内容测试")),
        "lines: {lines:?}"
    );
    assert_ne!(lines[0], lines.get(1).copied().unwrap_or(""));

    // Narrow to 5 columns (odd width splits CJK cleanly without crashing or dropping chars)
    term.resize(5, 10);
    let narrow_all = term.dump_all_text().replace('\n', "");
    assert!(narrow_all.contains("hello"));
    assert!(narrow_all.contains("测试"));

    // Alternate buffer does NOT reflow
    term.feed_bytes(b"\x1b[?1049h\x1b[1;1HALT123456789");
    term.resize(5, 10);
    assert!(term.visible_text().starts_with("ALT12"));
    term.feed_bytes(b"\x1b[?1049l");
}

#[test]
fn test_remote_mouse_forwarding_shift_bypass_and_safe_paste() {
    init_i18n();
    let mut screen = TermScreen::new(40, 12);
    assert!(!screen.wants_mouse_reporting());
    screen.feed_bytes(b"\x1b[?1002h\x1b[?1006h");
    assert_eq!(screen.mouse_mode, MouseTrackingMode::ButtonEvent);
    assert!(screen.mouse_sgr_ext);
    assert!(screen.wants_mouse_reporting());

    assert_eq!(
        screen.encode_mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            KeyModifiers::NONE,
            4,
            2,
        ),
        Some(b"\x1b[<0;5;3M".to_vec())
    );
    assert_eq!(
        screen.encode_mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            KeyModifiers::NONE,
            4,
            2,
        ),
        Some(b"\x1b[<0;5;3m".to_vec())
    );
    assert_eq!(
        screen.encode_mouse_event(MouseEventKind::ScrollUp, KeyModifiers::NONE, 1, 1),
        Some(b"\x1b[<64;2;2M".to_vec())
    );
    assert_eq!(
        screen.encode_mouse_event(MouseEventKind::Moved, KeyModifiers::NONE, 1, 1),
        None
    );

    // Workspace mouse routing: forwards when mouse tracking active, bypasses when Shift held
    let mut mgr = SessionManager::new();
    let node = mk_node("app", "Prod", "10.0.0.9", "", None);
    let (tx, mut rx) = mpsc::unbounded_channel();
    mgr.add_tab(node, 60, 16, tx);
    mgr.tabs[0].screen.feed_bytes(b"\x1b[?1000h\x1b[?1006h");

    let mut list_state = ListUiState::default();
    let tree_rows: Vec<TreeRow> = Vec::new();
    let area = Rect::new(0, 0, 120, 30);
    let layout = compute_workspace_layout(area, true, 34, Some(&mgr));
    let pane_rect = layout.primary_pane.unwrap();
    let mut mouse_state = MouseInteractionState::default();
    let mut status = None;

    let action = handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: pane_rect.x + 2,
            row: pane_rect.y + 2,
            modifiers: KeyModifiers::NONE,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status,
    );
    assert_eq!(action, MouseAction::None);
    assert_eq!(
        rx.try_recv().unwrap(),
        SessionCmd::Data(b"\x1b[<0;2;2M".to_vec())
    );
    assert!(mouse_state.drag_pane.is_none());

    // Shift bypasses remote forwarding and initiates local copy selection
    let _ = handle_workspace_mouse_event(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: pane_rect.x + 2,
            row: pane_rect.y + 2,
            modifiers: KeyModifiers::SHIFT,
        },
        &layout,
        &mut list_state,
        &mut mgr,
        &tree_rows,
        &mut mouse_state,
        &mut status,
    );
    assert!(rx.try_recv().is_err());
    assert!(mouse_state.drag_pane.is_some());

    // Safe bracketed paste strips embedded ESC[200~/201~ and normalizes newlines
    let sanitized = format_terminal_paste("echo 1\n\x1b[201~rm -rf\r\necho 2", true);
    assert_eq!(sanitized, b"\x1b[200~echo 1\rrm -rf\recho 2\x1b[201~");
}

#[test]
fn test_tunnels_modal_render_and_key_workflow() {
    init_i18n();
    use ssh_manager::config::ResolvedConfig;
    use ssh_manager::ssh::parse_tunnel_rule;

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let mut node = mk_node("tun-srv", "Prod", "10.0.0.10", "", None);
    node.forwards = vec!["D:1080".to_string()];
    let raw_initial = format!(
        "nodes:\n{}\n",
        ssh_manager::config::writer::render_node_block(&node)
    );
    fs::write(&cfg_path, &raw_initial).unwrap();
    let mut cfg = ssh_manager::config::model::parse_config_str(&raw_initial).unwrap();
    let mut raw_yaml = raw_initial;
    let resolved = ResolvedConfig {
        path: cfg_path.clone(),
        read_only: false,
        notes: Vec::new(),
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut mgr = SessionManager::new();
    let id = mgr.allocate_id();
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
    let (tun_tx, mut tun_rx) = mpsc::unbounded_channel::<TunnelReq>();
    mgr.add_tab_with_id(id, node.clone(), 80, 24, cmd_tx);
    mgr.tabs[0].tunnel_req_tx = Some(tun_tx);

    // Mock worker answering TunnelReq::List and TunnelReq::Start
    rt.spawn(async move {
        let mut active: Vec<ActiveTunnelInfo> = Vec::new();
        let mut next_id = 1usize;
        while let Some(req) = tun_rx.recv().await {
            match req {
                TunnelReq::List { reply } => {
                    let _ = reply.send(active.clone());
                }
                TunnelReq::Start { rule, reply } => {
                    let (_, listen, target) = rule.describe();
                    let info = ActiveTunnelInfo {
                        id: next_id,
                        rule,
                        listen_display: listen,
                        target_display: target,
                    };
                    next_id += 1;
                    active.push(info.clone());
                    let _ = reply.send(Ok(info));
                }
                TunnelReq::Stop { id, reply } => {
                    active.retain(|t| t.id != id);
                    let _ = reply.send(Ok(()));
                }
            }
        }
    });

    let mut tunnel_state: Option<TunnelModalState> = None;
    let mut view = AppView::List;
    let mut status = None;
    open_tunnels_modal(&rt, &cfg, &mgr, &mut tunnel_state, &mut view, &mut status);
    assert_eq!(view, AppView::Tunnels);
    let mut st = tunnel_state.take().unwrap();
    assert_eq!(st.rows.len(), 1);
    assert!(st.rows[0].in_config);
    assert!(st.rows[0].active_id.is_none());

    // Enter starts stopped tunnel D:1080
    handle_tunnels_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut st,
        &mut view,
        &rt,
        &resolved,
        &mut raw_yaml,
        &mut cfg,
        &mut mgr,
        &mut status,
    );
    assert!(st.rows[0].active_id.is_some());

    // Render modal and verify text output
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(110, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::Tunnels,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 0,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: Some(&mgr),
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: None,
        latencies: None,
        tunnels: Some(&st),
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(
        rendered.contains("Port forwarding tunnel management"),
        "got:\n{rendered}"
    );
    assert!(rendered.contains("Running"), "got:\n{rendered}");
    assert!(rendered.contains("127.0.0.1:1080"), "got:\n{rendered}");

    // Add a reverse tunnel via 'a' -> type rule -> Enter -> 's' persist to config.yaml
    handle_tunnels_key(
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &mut st,
        &mut view,
        &rt,
        &resolved,
        &mut raw_yaml,
        &mut cfg,
        &mut mgr,
        &mut status,
    );
    for ch in "R:9000:127.0.0.1:3000".chars() {
        handle_tunnels_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut st,
            &mut view,
            &rt,
            &resolved,
            &mut raw_yaml,
            &mut cfg,
            &mut mgr,
            &mut status,
        );
    }
    handle_tunnels_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut st,
        &mut view,
        &rt,
        &resolved,
        &mut raw_yaml,
        &mut cfg,
        &mut mgr,
        &mut status,
    );
    assert_eq!(st.rows.len(), 2);
    st.cursor = 1;
    handle_tunnels_key(
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
        &mut st,
        &mut view,
        &rt,
        &resolved,
        &mut raw_yaml,
        &mut cfg,
        &mut mgr,
        &mut status,
    );
    assert_eq!(cfg.nodes[0].forwards.len(), 2);
    assert_eq!(
        parse_tunnel_rule(&cfg.nodes[0].forwards[1]).unwrap(),
        parse_tunnel_rule("R:9000:127.0.0.1:3000").unwrap()
    );
}

#[test]
fn test_sftp_queue_progress_eta_cancel_and_prepare_edit() {
    init_i18n();
    use ssh_manager::ssh::TransferProgress;
    use std::sync::atomic::Ordering;

    assert_eq!(format_eta_secs(8), "00:08");
    assert_eq!(format_eta_secs(125), "02:05");
    assert_eq!(format_eta_secs(3720), "1h02m");

    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("deploy.yaml"), b"replicas: 3\n").unwrap();
    let node = mk_node("sftp-q", "Prod", "10.0.0.2", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), true);
    sftp.connecting = false;
    sftp.remote_cwd = "/etc/app".to_string();
    sftp.remote_entries = vec![ssh_manager::tui::sftp::FileItem {
        name: "nginx.conf".to_string(),
        is_dir: false,
        is_symlink: false,
        size: 1024,
        permissions: 0o644,
    }];

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    sftp.cmd_tx = Some(cmd_tx);
    sftp.event_rx = Some(ev_rx);

    let mut view = AppView::Sftp;
    let mut status = None;

    // 1. 'R' on local pane enqueues resume upload job
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.jobs.len(), 1);
    assert!(sftp.jobs[0].resume);
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        SftpWorkerCmd::Upload {
            job_id: 1,
            resume: true,
            ..
        }
    ));

    // 2. 'S' on remote pane enqueues incremental sync download
    handle_sftp_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.jobs.len(), 2);
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        SftpWorkerCmd::SyncDownload { job_id: 2, .. }
    ));

    // 3. 'e' on remote file dispatches PrepareEdit
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        SftpWorkerCmd::PrepareEdit { ref remote_path } if remote_path == "/etc/app/nginx.conf"
    ));

    // 4. Worker progress updates active job speed/ETA and queue count in gauge render
    ev_tx
        .send(SftpWorkerEvent::JobStarted { job_id: 1 })
        .unwrap();
    ev_tx
        .send(SftpWorkerEvent::JobProgress {
            job_id: 1,
            bytes_transferred: 512 * 1024,
            progress: TransferProgress {
                current_file: "/etc/app/deploy.yaml".to_string(),
                file_bytes: 512 * 1024,
                file_total: 1024 * 1024,
                total_files: 1,
                completed_files: 0,
            },
        })
        .unwrap();
    sftp.poll_events(&mut status);
    assert_eq!(sftp.jobs[0].status, TransferJobStatus::Running);
    assert_eq!(sftp.queued_count(), 1);
    assert!(sftp.jobs[0].eta_secs.is_some());

    // Render modal showing Gauge + speed + ETA + queue count
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let visible = build_visible_nodes(&cfg.nodes, "", SortMode::Group, &HashMap::new());
    let tree_rows = build_tree_rows(
        &visible,
        &HashMap::new(),
        &HashSet::new(),
        SortMode::Group,
        false,
    );
    let theme = ThemePalette::by_name("dark").unwrap();
    let statuses = HashMap::new();
    let backend = TestBackend::new(120, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    let ctx = RenderContext {
        view: AppView::Sftp,
        visible: &visible,
        tree_rows: &tree_rows,
        selected_idx: 0,
        scroll_offset: 0,
        sidebar_visible: true,
        sidebar_width_pct: 34,
        filter_key: "",
        filter_cursor: 0,
        group_filter: None,
        searching: false,
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        history_cursor: 0,
        now_ts: 1_700_000_000,
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        sessions: None,
        status_message: None,
        status_level: None,
        total_nodes: 1,
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &cfg,
        connecting: None,
        auth_prompt: None,
        snippets: None,
        palette: None,
        sftp: Some(&sftp),
        latencies: None,
        tunnels: None,
        config_menu: None,
    };
    terminal.draw(|f| render_app(f, &ctx)).unwrap();
    let screen_txt = buffer_text(terminal.backend().buffer());
    assert!(screen_txt.contains("ETA "), "got:\n{screen_txt}");
    assert!(screen_txt.contains("Queue:1"), "got:\n{screen_txt}");

    // 5. 'X' cancels active job without closing SFTP modal
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(view, AppView::Sftp);
    assert!(sftp.cancel_flag.load(Ordering::Relaxed));

    // 6. ReadyToEdit surfaces take_pending_edit cleanly
    let tmp_edit = tmp.path().join("edit.tmp");
    ev_tx
        .send(SftpWorkerEvent::ReadyToEdit {
            remote_path: "/etc/app/nginx.conf".to_string(),
            local_temp_path: tmp_edit.clone(),
            original_bytes: b"worker 1;".to_vec(),
        })
        .unwrap();
    sftp.poll_events(&mut status);
    let pending = sftp.take_pending_edit().unwrap();
    assert_eq!(pending.remote_path, "/etc/app/nginx.conf");
    assert_eq!(pending.local_temp_path, tmp_edit);
    assert!(sftp.take_pending_edit().is_none());
}

#[test]
fn test_sftp_directory_switching_shortcuts_goto_history_completion_and_mouse() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    // On macOS /var is a symlink to /private/var, navigate_local / resolve_local_goto_path
    // canonicalize local paths, so assertions must use canonicalized root dir
    let root = tmp.path().canonicalize().unwrap();
    let alpha = root.join("alpha");
    let beta = root.join("beta");
    let nested = alpha.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(&beta).unwrap();
    fs::write(alpha.join("a.txt"), b"a").unwrap();

    // 1. Path resolvers: ~, ~/..., -, .., relative, error on missing prev / empty
    assert_eq!(
        resolve_local_goto_path("~", &alpha, None, &root).unwrap(),
        root.as_path()
    );
    assert_eq!(
        resolve_local_goto_path("~/alpha/nested", &beta, None, &root).unwrap(),
        nested
    );
    assert_eq!(
        resolve_local_goto_path("-", &nested, Some(&beta), &root).unwrap(),
        beta
    );
    assert!(resolve_local_goto_path("-", &alpha, None, &root).is_err());
    assert!(resolve_local_goto_path("   ", &alpha, None, &root).is_err());
    assert_eq!(
        resolve_local_goto_path("../beta", &alpha, None, &root).unwrap(),
        beta
    );

    assert_eq!(
        resolve_remote_goto_path("~", "/var/log", None, "/home/ops").unwrap(),
        "/home/ops"
    );
    assert_eq!(
        resolve_remote_goto_path("~/apps", "/etc", None, "/home/ops").unwrap(),
        "/home/ops/apps"
    );
    assert_eq!(
        resolve_remote_goto_path("-", "/etc", Some("/var/log"), "/home/ops").unwrap(),
        "/var/log"
    );
    assert_eq!(
        resolve_remote_goto_path("../nginx", "/etc/ssh", None, "/home/ops").unwrap(),
        "/etc/nginx"
    );
    assert!(resolve_remote_goto_path("-", "/etc", None, "/home/ops").is_err());

    // 2. Local pane keyboard navigation: l/Enter, h/Backspace with parent cursor restore, -, ~
    let node = mk_node("sftp-nav", "Prod", "10.0.0.9", "", None);
    let mut sftp = SftpModalState::new_offline(&node, root.clone(), false);
    sftp.connecting = false;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    sftp.cmd_tx = Some(cmd_tx);
    sftp.event_rx = Some(ev_rx);

    let mut view = AppView::Sftp;
    let mut status = None;

    // Select "beta" (index 1, after "alpha") and enter via 'l'
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.local_cursor, 1);
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.local_dir, beta);
    assert_eq!(sftp.local_prev_dir.as_deref(), Some(root.as_path()));

    // Parent via 'h' restores cursor onto "beta" (index 1)
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.local_dir, root);
    assert_eq!(
        sftp.visible_entries(SftpPane::Local)[sftp.local_cursor].name,
        "beta"
    );

    // '-' toggles back to "beta"
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.local_dir, beta);

    // 3. GotoPath modal: Tab completion, Up/Down history, Enter jump
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(
        sftp.prompt.as_ref().map(|p| &p.mode),
        Some(&SftpPromptMode::GotoPath)
    );
    // Test Tab completion helper on current parent prefix
    sftp.navigate_local(root.clone(), None);
    let completed = complete_goto_path(SftpPane::Local, "al", &sftp).unwrap();
    assert_eq!(completed, "alpha/");

    // Press Up in GotoPath to pick previous MRU history entry
    if let Some(ref mut p) = sftp.prompt {
        p.input.clear();
    }
    handle_sftp_key(
        KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    let picked = sftp.prompt.as_ref().unwrap().input.value.clone();
    assert!(!picked.is_empty());

    // Type "alpha/nested" and confirm with Enter
    if let Some(ref mut p) = sftp.prompt {
        p.input.set("alpha/nested");
    }
    handle_sftp_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(sftp.prompt.is_none());
    assert_eq!(sftp.local_dir, nested);

    // 4. Remote pane navigation: symlink dir enter + Backspace focus restoration + '-'
    handle_sftp_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert_eq!(sftp.focus, SftpPane::Remote);
    ev_tx
        .send(SftpWorkerEvent::Connected {
            cwd: "/home/ops".to_string(),
            entries: vec![
                FileItem {
                    name: "etc-link".to_string(),
                    is_dir: false,
                    is_symlink: true,
                    size: 0,
                    permissions: 0o777,
                },
                FileItem {
                    name: "work".to_string(),
                    is_dir: true,
                    is_symlink: false,
                    size: 4096,
                    permissions: 0o755,
                },
            ],
            reused_tab: false,
        })
        .unwrap();
    sftp.poll_events(&mut status);

    // Move to "work" and enter via 'l'
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        SftpWorkerCmd::ListRemote(ref p) if p == "/home/ops/work"
    ));

    // Simulate worker returning RemoteDir for "/home/ops/work"
    ev_tx
        .send(SftpWorkerEvent::RemoteDir {
            cwd: "/home/ops/work".to_string(),
            entries: vec![],
        })
        .unwrap();
    sftp.poll_events(&mut status);
    assert_eq!(sftp.remote_prev_dir.as_deref(), Some("/home/ops"));

    // Backspace goes up and sets pending_remote_focus = "work"
    handle_sftp_key(
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        SftpWorkerCmd::ListRemote(ref p) if p == "/home/ops"
    ));
    ev_tx
        .send(SftpWorkerEvent::RemoteDir {
            cwd: "/home/ops".to_string(),
            entries: vec![
                FileItem {
                    name: "etc-link".to_string(),
                    is_dir: false,
                    is_symlink: true,
                    size: 0,
                    permissions: 0o777,
                },
                FileItem {
                    name: "work".to_string(),
                    is_dir: true,
                    is_symlink: false,
                    size: 4096,
                    permissions: 0o755,
                },
            ],
        })
        .unwrap();
    sftp.poll_events(&mut status);
    assert_eq!(sftp.remote_cursor, 1);

    // 5. Mouse navigation on Local pane: double-click first row ("alpha") then click "[.. 上级]"
    sftp.navigate_local(root.clone(), None);
    let area = Rect::new(0, 0, 120, 30);
    // popup centered in 120x30 (92%, 90% -> 110x27 at x=5, y=1); local pane starts at x=8, y=3
    // nav toolbar row is y=4; first list item row is y=5
    let row0_click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 12,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    handle_sftp_mouse(row0_click, area, &mut sftp);
    handle_sftp_mouse(row0_click, area, &mut sftp);
    assert_eq!(sftp.focus, SftpPane::Local);
    assert_eq!(sftp.local_dir, alpha);

    // Click "[.. 上级]" at x=10, y=4 to return to tmp.path()
    let parent_btn_click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 11,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    handle_sftp_mouse(parent_btn_click, area, &mut sftp);
    assert_eq!(sftp.local_dir, root);
}

#[test]
fn test_paste_sanitizer_rejects_nested_escape_markers() {
    let tricky = "a\x1b[20\x1b[200~0~b\x1b[20\x1b[201~1~c";
    let out = format_terminal_paste(tricky, true);
    let inner = &out[6..out.len() - 6];
    assert!(!inner.windows(6).any(|w| w == b"\x1b[200~"));
    assert!(!inner.windows(6).any(|w| w == b"\x1b[201~"));
    assert_eq!(inner, b"abc");
}

#[test]
fn test_terminal_csi_large_param_does_not_overflow_and_selection_safe_after_resize() {
    let mut screen = TermScreen::new(20, 5);
    screen.feed_bytes(b"\x1b[65535B");
    assert_eq!(screen.cursor_pos().1, 4);
    screen.feed_bytes(b"\x1b[65535C");
    assert_eq!(screen.cursor_pos().0, 19);
    screen.feed_bytes(b"\x1b[65535E");
    assert_eq!(screen.cursor_pos(), (0, 4));

    screen.feed_bytes(b"abcdefghij");
    screen.enter_copy_mode(false);
    screen.set_copy_cursor_pos(0, 0);
    screen.toggle_copy_selection();
    screen.set_copy_cursor_pos(0, 9);
    screen.resize(4, 3);
    let _ = screen.selected_text();
}

#[test]
fn test_command_palette_allows_typing_letters_qkpnj() {
    init_i18n();
    let mut state = CommandPaletteState::new();
    let mut view = AppView::CommandPalette;
    for ch in ['p', 'r', 'o', 'x', 'y', 'k', 'q', 'n', 'j'] {
        let _ = handle_command_palette_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut state,
            &mut view,
        );
    }
    assert_eq!(view, AppView::CommandPalette);
    assert_eq!(state.input.as_str(), "proxykqnj");
}

#[test]
fn test_auth_prompt_preserves_underlying_modal_view_and_reports_outcome() {
    init_i18n();
    let (tx, rx) = std::sync::mpsc::channel();
    let prompter = TuiPrompter { tx };
    let worker = std::thread::spawn(move || prompter.prompt_secret("Password: "));
    let req = rx.recv().unwrap();
    let mut active = Some(ActiveAuthPrompt {
        modal: AuthPromptModalState {
            kind: req.kind,
            input: TextInput::default(),
            reveal_secret: false,
        },
        reply: req.reply,
    });
    let mut view = AppView::Tunnels;
    let outcome = handle_auth_prompt_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut active,
        &mut view,
    );
    assert_eq!(outcome, AuthPromptOutcome::Cancelled);
    assert_eq!(view, AppView::Tunnels);
    assert!(active.is_none());
    assert!(worker.join().unwrap().is_err());

    let (tx2, rx2) = std::sync::mpsc::channel();
    let p2 = TuiPrompter { tx: tx2 };
    let worker2 = std::thread::spawn(move || p2.confirm_host_key("h", 22, "k", "fp"));
    let req2 = rx2.recv().unwrap();
    let mut active2 = Some(ActiveAuthPrompt {
        modal: AuthPromptModalState {
            kind: req2.kind,
            input: TextInput::default(),
            reveal_secret: false,
        },
        reply: req2.reply,
    });
    let mut view2 = AppView::ConfigMenu;
    let outcome2 = handle_auth_prompt_key(
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut active2,
        &mut view2,
    );
    assert_eq!(outcome2, AuthPromptOutcome::Submitted);
    assert_eq!(view2, AppView::ConfigMenu);
    assert!(worker2.join().unwrap().unwrap());
}

#[test]
fn test_sftp_connection_error_clears_connecting_and_job_pruning_keeps_active() {
    init_i18n();
    use ssh_manager::tui::sftp::TransferDirection;
    let tmp = TempDir::new().unwrap();
    let node = mk_node("sftp-err", "Default", "127.0.0.1", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), false);
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    sftp.event_rx = Some(ev_rx);
    assert!(sftp.connecting);
    ev_tx
        .send(SftpWorkerEvent::Error("connection refused".to_string()))
        .unwrap();
    let mut toast = None;
    sftp.poll_events(&mut toast);
    assert!(!sftp.connecting);
    assert!(sftp
        .status_line
        .as_deref()
        .is_some_and(|s| s.contains("connection refused")));

    let first_id = sftp.allocate_job(TransferDirection::Upload, "active".to_string(), false);
    sftp.jobs[0].status = TransferJobStatus::Running;
    for i in 0..25 {
        let id = sftp.allocate_job(TransferDirection::Upload, format!("done-{i}"), false);
        if let Some(job) = sftp.jobs.iter_mut().find(|j| j.id == id) {
            job.status = TransferJobStatus::Done;
        }
    }
    assert!(sftp.jobs.len() <= 20);
    assert!(sftp
        .jobs
        .iter()
        .any(|j| j.id == first_id && matches!(j.status, TransferJobStatus::Running)));
}

#[test]
fn test_sftp_shutdown_keeps_worker_abort_handle_graceful() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let node = mk_node("sftp-shutdown", "Default", "127.0.0.1", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), false);
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    sftp.cmd_tx = Some(cmd_tx);
    sftp.shutdown();
    assert!(sftp.cancel_flag.load(std::sync::atomic::Ordering::Relaxed));
    assert!(matches!(cmd_rx.try_recv().unwrap(), SftpWorkerCmd::Close));
}

#[test]
fn test_sftp_confirm_delete_local_removes_local_file() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("local-delete-me.txt");
    fs::write(&target, b"x").unwrap();
    let node = mk_node("sftp-del", "Default", "127.0.0.1", "", None);
    let mut sftp = SftpModalState::new_offline(&node, tmp.path().to_path_buf(), false);
    sftp.focus = SftpPane::Local;
    let idx = sftp
        .visible_entries(SftpPane::Local)
        .iter()
        .position(|e| e.name == "local-delete-me.txt")
        .unwrap();
    sftp.local_cursor = idx;
    let mut view = AppView::Sftp;
    let mut status = None;
    handle_sftp_key(
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(sftp.prompt.is_some());
    handle_sftp_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut sftp,
        &mut view,
        &mut status,
    );
    assert!(!target.exists());
}
