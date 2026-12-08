use ratatui::backend::TestBackend;
use ratatui::Terminal;
use ssh_manager::config::model::{AuthType, ConfigFile, Node, ProbeMode};
use ssh_manager::history::HistoryEntry;
use ssh_manager::probe::ProbeStatus;
use ssh_manager::tui::filter::{build_visible_nodes, highlight_byte_ranges, SortMode};
use ssh_manager::tui::form::{FormField, NodeFormState};
use ssh_manager::tui::render::{
    pad_to_display_width, render_app, truncate_display_width, AppView, RenderContext,
};
use ssh_manager::tui::theme::{load_theme, save_theme, ThemePalette, THEME_NAMES};
use std::collections::HashMap;
use tempfile::TempDir;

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
    }
}

#[test]
fn test_all_12_themes_loaded_and_persisted() {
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
    let mixed = "生产环境Web节点01";
    let truncated = truncate_display_width(mixed, 10);
    assert!(unicode_width::UnicodeWidthStr::width(truncated.as_str()) <= 10);
    assert!(truncated.ends_with("..."));

    let padded = pad_to_display_width("中文ab", 10);
    assert_eq!(unicode_width::UnicodeWidthStr::width(padded.as_str()), 10);
}

#[test]
fn test_form_add_edit_jump_probe_and_undo_delete_buffer() {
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
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node("生产应用", "Prod", "10.0.0.10", "prod,api", Some("bastion")),
    ];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Up);
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let theme = ThemePalette::by_name("tokyo-night").unwrap();

    for view in [AppView::List, AppView::Preview, AppView::Help] {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let history = vec![HistoryEntry {
            name: "生产应用".to_string(),
            host: "10.0.0.10".to_string(),
            ts: 1_700_000_000,
        }];
        let ctx = RenderContext {
            view,
            visible: &visible,
            selected_idx: 1,
            scroll_offset: 0,
            filter_key: "",
            delete_mode: false,
            sort_mode: SortMode::Group,
            theme: &theme,
            statuses: &statuses,
            history: &history,
            theme_cursor: 0,
            form: None,
            io_prompt: None,
            status_message: None,
            total_nodes: nodes.len(),
            config_path: "~/.config/ssh-manager/config.yaml",
            cfg: &ConfigFile {
                nodes: nodes.clone(),
            },
        };
        terminal.draw(|f| render_app(f, &ctx)).unwrap();
        let rendered = buffer_text(terminal.backend().buffer());
        match view {
            AppView::List => {
                assert!(rendered.contains("生产应用"));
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
    let nodes = vec![
        mk_node("bastion", "Infra", "1.2.3.4", "jump", None),
        mk_node("生产应用", "Prod", "10.0.0.10", "prod,api", Some("bastion")),
    ];
    let mut statuses = HashMap::new();
    statuses.insert(1usize, ProbeStatus::Up);
    statuses.insert(2usize, ProbeStatus::Down);
    let visible = build_visible_nodes(&nodes, "", SortMode::Group, &statuses);
    let theme = ThemePalette::by_name("catppuccin").unwrap();

    // Verify full-width row highlight extends to the trailing empty area of the selected row.
    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let list_ctx = RenderContext {
        view: AppView::List,
        visible: &visible,
        selected_idx: 1,
        scroll_offset: 0,
        filter_key: "",
        delete_mode: false,
        sort_mode: SortMode::Group,
        theme: &theme,
        statuses: &statuses,
        history: &[],
        theme_cursor: 0,
        form: None,
        io_prompt: None,
        status_message: None,
        total_nodes: nodes.len(),
        config_path: "~/.config/ssh-manager/config.yaml",
        cfg: &ConfigFile {
            nodes: nodes.clone(),
        },
    };
    terminal.draw(|f| render_app(f, &list_ctx)).unwrap();
    let buf = terminal.backend().buffer();
    // List starts at y=3 (header 0..3), inner starts at y=4, selected_idx=1 is at y=5.
    let trailing_cell = buf.cell((95, 5)).unwrap();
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
    assert!(form_text.contains("添加新节点"));
    assert!(form_text.contains("探活"));
    assert!(form_text.contains("Ctrl+S"));
}
