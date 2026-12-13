pub use crate::config::model::{ConfigFile, Node};
pub use crate::history::HistoryEntry;
pub use crate::probe::ProbeStatus;
use crate::t;
pub use crate::tui::filter::{SortMode, VisibleNode};
pub use crate::tui::form::NodeFormState;
pub use crate::tui::input::TextInput;
pub use crate::tui::session::{ActiveTunnelInfo, SessionManager};
pub use crate::tui::theme::ThemePalette;
pub use crate::tui::tree::TreeRow;
use std::collections::HashMap;

/// Toast 提示等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warn,
    Error,
}

/// TUI 主视图枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView {
    List,
    Connecting,
    AuthPrompt,
    Preview,
    Help,
    History,
    ThemePicker,
    Form,
    ExportMenu,
    ImportMenu,
    Snippets,
    CommandPalette,
    Sftp,
    Tunnels,
    ConfigMenu,
}

/// 配置菜单项类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigMenuItem {
    Lang,
    Theme,
    SidebarWidth,
    ProbeMode,
    Save,
    Cancel,
}

/// 配置菜单状态。
#[derive(Debug, Clone)]
pub struct ConfigMenuState {
    pub cursor: usize,
    pub items: Vec<ConfigMenuItem>,
    pub lang_index: usize, // 0=en-US, 1=zh-CN
    pub theme_index: usize,
    pub sidebar_width: u16,
    pub probe_index: usize, // 0=tcp, 1=icmp, 2=none
    pub editing: bool,      // 是否正在编辑当前项
    pub input_text: String, // 编辑时的输入文本
}

impl ConfigMenuState {
    pub fn new(
        cfg: &crate::config::model::ConfigFile,
        theme_name: &str,
        sidebar_width: u16,
    ) -> Self {
        let lang_index = if cfg.lang.as_deref() == Some("zh-CN") {
            1
        } else {
            0
        };
        let theme_index = match theme_name {
            "dark" => 0,
            "light" => 1,
            "ocean" => 2,
            "sunset" => 3,
            "forest" => 3,
            _ => 0,
        };
        let probe_index = 0; // 默认 tcp
        let items = vec![
            ConfigMenuItem::Lang,
            ConfigMenuItem::Theme,
            ConfigMenuItem::SidebarWidth,
            ConfigMenuItem::ProbeMode,
            ConfigMenuItem::Save,
            ConfigMenuItem::Cancel,
        ];
        Self {
            cursor: 0,
            items,
            lang_index,
            theme_index,
            sidebar_width,
            probe_index,
            editing: false,
            input_text: String::new(),
        }
    }

    pub fn item_labels(&self) -> Vec<(String, String)> {
        let mut v = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let label = match item {
                ConfigMenuItem::Lang => {
                    let val = if self.lang_index == 1 {
                        "zh-CN"
                    } else {
                        "en-US"
                    };
                    ("Language".to_string(), val.to_string())
                }
                ConfigMenuItem::Theme => {
                    let val = match self.theme_index {
                        0 => "dark",
                        1 => "light",
                        2 => "ocean",
                        3 => "sunset",
                        _ => "dark",
                    };
                    ("Theme".to_string(), val.to_string())
                }
                ConfigMenuItem::SidebarWidth => (
                    "Sidebar width (%)".to_string(),
                    self.sidebar_width.to_string(),
                ),
                ConfigMenuItem::ProbeMode => {
                    let val = match self.probe_index {
                        0 => "tcp",
                        1 => "icmp",
                        _ => "none",
                    };
                    ("Probe mode".to_string(), val.to_string())
                }
                ConfigMenuItem::Save => ("Save & Exit".to_string(), String::new()),
                ConfigMenuItem::Cancel => ("Cancel".to_string(), String::new()),
            };
            v.push((label.0, label.1));
        }
        v
    }
}

/// 命令面板动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteAction {
    AddNode,
    EditSelected,
    CloneSelected,
    PreviewSelected,
    ConnectSelected,
    ConnectNewTabSelected,
    OpenSftp,
    OpenSnippets,
    OpenTunnels,
    ToggleSplitMode,
    SwapSplitPanes,
    ToggleSidebar,
    WidenSidebar,
    NarrowSidebar,
    ResetSidebarWidth,
    ToggleComposeBar,
    ToggleMouseCapture,
    OpenHistory,
    OpenThemePicker,
    ExportConfig,
    ImportConfig,
    OpenHelp,
    RefreshProbe,
    ToggleCopyMode,
    SaveTerminalLog,
    ReconnectTab,
    ToggleAutoReconnect,
}

/// 命令面板菜单项。
#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub label: String,
    pub shortcut: &'static str,
    pub keywords: &'static str,
    pub action: PaletteAction,
}

/// 命令面板状态。
#[derive(Debug, Clone)]
pub struct CommandPaletteState {
    pub input: TextInput,
    pub cursor: usize,
    pub items: Vec<PaletteItem>,
}

impl Default for CommandPaletteState {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandPaletteState {
    pub fn new() -> Self {
        Self {
            input: TextInput::default(),
            cursor: 0,
            items: vec![
                PaletteItem {
                    label: t!("tui.help_connect"),
                    shortcut: "Enter",
                    keywords: "connect open tab session ssh lianjie",
                    action: PaletteAction::ConnectSelected,
                },
                PaletteItem {
                    label: t!("tui.help_force_new_tab"),
                    shortcut: "Shift+Enter",
                    keywords: "new tab connect split session",
                    action: PaletteAction::ConnectNewTabSelected,
                },
                PaletteItem {
                    label: t!("tui.help_sftp"),
                    shortcut: "F11 / Alt+F",
                    keywords: "sftp file transfer upload download xftp wenjian",
                    action: PaletteAction::OpenSftp,
                },
                PaletteItem {
                    label: t!("tui.help_snippets_label"),
                    shortcut: "F9 / Alt+S",
                    keywords: "snippets commands template pianduan",
                    action: PaletteAction::OpenSnippets,
                },
                PaletteItem {
                    label: t!("tui.help_tunnel"),
                    shortcut: "Alt+T",
                    keywords: "tunnel forward port proxy socks suidao duankouzhuanfa",
                    action: PaletteAction::OpenTunnels,
                },
                PaletteItem {
                    label: t!("tui.help_split_toggle"),
                    shortcut: "F3 / Ctrl+\\",
                    keywords: "split pane layout window",
                    action: PaletteAction::ToggleSplitMode,
                },
                PaletteItem {
                    label: t!("tui.help_swap_panes"),
                    shortcut: "Alt+X",
                    keywords: "swap exchange split pane",
                    action: PaletteAction::SwapSplitPanes,
                },
                PaletteItem {
                    label: t!("tui.help_sidebar_focus"),
                    shortcut: "F2 / Ctrl+B",
                    keywords: "sidebar tree focus toggle",
                    action: PaletteAction::ToggleSidebar,
                },
                PaletteItem {
                    label: t!("tui.help_widen_sidebar"),
                    shortcut: "> / Alt+=",
                    keywords: "sidebar widen resize width bigger",
                    action: PaletteAction::WidenSidebar,
                },
                PaletteItem {
                    label: t!("tui.help_narrow_sidebar"),
                    shortcut: "< / Alt+-",
                    keywords: "sidebar narrow shrink resize width smaller",
                    action: PaletteAction::NarrowSidebar,
                },
                PaletteItem {
                    label: t!("tui.help_reset_sidebar"),
                    shortcut: "0",
                    keywords: "sidebar reset default width",
                    action: PaletteAction::ResetSidebarWidth,
                },
                PaletteItem {
                    label: t!("tui.help_broadcast"),
                    shortcut: "F6 / Alt+B",
                    keywords: "broadcast compose multi command",
                    action: PaletteAction::ToggleComposeBar,
                },
                PaletteItem {
                    label: t!("tui.help_mouse"),
                    shortcut: "Alt+M",
                    keywords: "mouse wheel copy select toggle",
                    action: PaletteAction::ToggleMouseCapture,
                },
                PaletteItem {
                    label: t!("tui.help_copy_mode"),
                    shortcut: "F8 / Alt+V",
                    keywords: "copy selection terminal yank",
                    action: PaletteAction::ToggleCopyMode,
                },
                PaletteItem {
                    label: t!("tui.help_save_log"),
                    shortcut: "F10",
                    keywords: "save log export terminal",
                    action: PaletteAction::SaveTerminalLog,
                },
                PaletteItem {
                    label: t!("tui.help_reconnect"),
                    shortcut: "Alt+R / Enter",
                    keywords: "reconnect retry session tab chonglian",
                    action: PaletteAction::ReconnectTab,
                },
                PaletteItem {
                    label: t!("tui.help_auto_reconnect"),
                    shortcut: "",
                    keywords: "auto reconnect keepalive backoff zidongchonglian",
                    action: PaletteAction::ToggleAutoReconnect,
                },
                PaletteItem {
                    label: t!("tui.help_add_node"),
                    shortcut: "a",
                    keywords: "add new host node create",
                    action: PaletteAction::AddNode,
                },
                PaletteItem {
                    label: t!("tui.help_edit_node"),
                    shortcut: "e",
                    keywords: "edit modify node config",
                    action: PaletteAction::EditSelected,
                },
                PaletteItem {
                    label: t!("tui.help_clone_node"),
                    shortcut: "c",
                    keywords: "clone duplicate copy node",
                    action: PaletteAction::CloneSelected,
                },
                PaletteItem {
                    label: t!("tui.help_preview_label"),
                    shortcut: "p",
                    keywords: "preview info jump probe",
                    action: PaletteAction::PreviewSelected,
                },
                PaletteItem {
                    label: t!("tui.help_refresh_label"),
                    shortcut: "F5",
                    keywords: "probe refresh ping tcp health",
                    action: PaletteAction::RefreshProbe,
                },
                PaletteItem {
                    label: t!("tui.help_history"),
                    shortcut: "r",
                    keywords: "history recent reconnect",
                    action: PaletteAction::OpenHistory,
                },
                PaletteItem {
                    label: t!("tui.help_theme"),
                    shortcut: "t",
                    keywords: "theme color palette dark light",
                    action: PaletteAction::OpenThemePicker,
                },
                PaletteItem {
                    label: t!("tui.help_export"),
                    shortcut: "Shift+E",
                    keywords: "export yaml ssh base64",
                    action: PaletteAction::ExportConfig,
                },
                PaletteItem {
                    label: t!("tui.help_import"),
                    shortcut: "Shift+I",
                    keywords: "import ssh config yaml base64",
                    action: PaletteAction::ImportConfig,
                },
                PaletteItem {
                    label: t!("tui.help_shortcuts"),
                    shortcut: "?",
                    keywords: "help shortcuts manual guide",
                    action: PaletteAction::OpenHelp,
                },
            ],
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let query = self.input.as_str().trim().to_ascii_lowercase();
        if query.is_empty() {
            return (0..self.items.len()).collect();
        }
        let tokens: Vec<&str> = query.split_whitespace().collect();
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let hay = format!(
                    "{} {} {}",
                    item.label.to_ascii_lowercase(),
                    item.shortcut.to_ascii_lowercase(),
                    item.keywords.to_ascii_lowercase()
                );
                tokens.iter().all(|tok| hay.contains(tok)).then_some(idx)
            })
            .collect()
    }
}

/// 认证提示模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPromptKind {
    Secret {
        prompt: String,
    },
    Text {
        prompt: String,
    },
    ConfirmHostKey {
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
    },
}

/// 认证提示模态状态。
#[derive(Debug, Clone)]
pub struct AuthPromptModalState {
    pub kind: AuthPromptKind,
    pub input: TextInput,
    pub reveal_secret: bool,
}

/// 命令片段。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandSnippet {
    pub title: String,
    pub command: String,
    #[serde(skip, default)]
    pub builtin: bool,
}

/// 新增/编辑片段的草稿。
#[derive(Debug, Clone, Default)]
pub struct SnippetAddDraft {
    pub title: TextInput,
    pub command: TextInput,
    pub editing_command: bool,
}

/// 片段面板状态。
#[derive(Debug, Clone, Default)]
pub struct SnippetsState {
    pub items: Vec<CommandSnippet>,
    pub cursor: usize,
    pub adding: Option<SnippetAddDraft>,
    pub filter: TextInput,
    pub searching: bool,
    pub local_cursor: usize,
    pub remote_cursor: usize,
    pub config_dir: std::path::PathBuf,
}

impl SnippetsState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        let query = self.filter.as_str().trim().to_ascii_lowercase();
        if query.is_empty() {
            return (0..self.items.len()).collect();
        }
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, snip)| {
                (snip.title.to_ascii_lowercase().contains(&query)
                    || snip.command.to_ascii_lowercase().contains(&query))
                .then_some(idx)
            })
            .collect()
    }
}

/// IO 提示状态（导出/导入）。
#[derive(Debug, Clone)]
pub struct IoPromptState {
    pub title: String,
    pub prompt: String,
    pub input: String,
    pub input_cursor: usize,
    pub output_preview: Option<String>,
    pub mode: IoInputMode,
}

/// IO 输入模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoInputMode {
    ChooseExport,
    ExportFilePath,
    ExportSshConfigPath,
    ShowBase64,
    ChooseImport,
    ImportBase64,
    ImportFilePath,
    ImportSshConfigPath,
}

/// 隧道行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelRow {
    pub raw_rule: String,
    pub rule: crate::ssh::TunnelRule,
    pub active_id: Option<usize>,
    pub listen_display: String,
    pub target_display: String,
    pub in_config: bool,
}

/// 隧道模态状态。
#[derive(Debug, Clone)]
pub struct TunnelModalState {
    pub tab_id: usize,
    pub node_name: String,
    pub original_node_id: Option<usize>,
    pub rows: Vec<TunnelRow>,
    pub cursor: usize,
    pub adding: Option<TextInput>,
    pub error: Option<String>,
}

impl TunnelModalState {
    pub fn from_session(
        tab_id: usize,
        node: &Node,
        original_node_id: Option<usize>,
        active: &[ActiveTunnelInfo],
        prior_rows: &[TunnelRow],
    ) -> Self {
        let mut rows = Vec::new();
        let mut seen_rules: Vec<crate::ssh::TunnelRule> = Vec::new();

        for a in active {
            let in_config = node
                .forwards
                .iter()
                .filter_map(|raw| crate::ssh::parse_tunnel_rule(raw).ok())
                .any(|r| r == a.rule);
            rows.push(TunnelRow {
                raw_rule: a.rule.to_config_string(),
                rule: a.rule.clone(),
                active_id: Some(a.id),
                listen_display: a.listen_display.clone(),
                target_display: a.target_display.clone(),
                in_config,
            });
            seen_rules.push(a.rule.clone());
        }

        for raw in &node.forwards {
            if let Ok(rule) = crate::ssh::parse_tunnel_rule(raw) {
                if !seen_rules.iter().any(|r| r == &rule) {
                    let (_, listen_display, target_display) = rule.describe();
                    rows.push(TunnelRow {
                        raw_rule: raw.to_string(),
                        rule: rule.clone(),
                        active_id: None,
                        listen_display,
                        target_display,
                        in_config: true,
                    });
                    seen_rules.push(rule);
                }
            }
        }

        for old in prior_rows {
            if !seen_rules.iter().any(|r| r == &old.rule) {
                rows.push(TunnelRow {
                    raw_rule: old.raw_rule.clone(),
                    rule: old.rule.clone(),
                    active_id: None,
                    listen_display: old.listen_display.clone(),
                    target_display: old.target_display.clone(),
                    in_config: false,
                });
                seen_rules.push(old.rule.clone());
            }
        }

        Self {
            tab_id,
            node_name: node.name.clone(),
            original_node_id,
            rows,
            cursor: 0,
            adding: None,
            error: None,
        }
    }
}

/// 渲染上下文，承载当前帧所需全部数据。
pub struct RenderContext<'a> {
    pub view: AppView,
    pub visible: &'a [VisibleNode],
    pub tree_rows: &'a [TreeRow],
    pub selected_idx: usize,
    pub scroll_offset: usize,
    pub sidebar_visible: bool,
    pub sidebar_width_pct: u16,
    pub filter_key: &'a str,
    pub filter_cursor: usize,
    pub group_filter: Option<&'a str>,
    pub searching: bool,
    pub delete_mode: bool,
    pub sort_mode: SortMode,
    pub theme: &'a ThemePalette,
    pub statuses: &'a HashMap<usize, ProbeStatus>,
    pub history: &'a [HistoryEntry],
    pub history_cursor: usize,
    pub now_ts: i64,
    pub theme_cursor: usize,
    pub form: Option<&'a NodeFormState>,
    pub io_prompt: Option<&'a IoPromptState>,
    pub sessions: Option<&'a SessionManager>,
    pub status_message: Option<&'a str>,
    pub status_level: Option<ToastLevel>,
    pub total_nodes: usize,
    pub config_path: &'a str,
    pub cfg: &'a ConfigFile,
    /// 正在连接的节点信息，Some 时在 TUI 中显示"连接中..."覆盖层
    pub connecting: Option<&'a crate::tui::app_state::ConnectingInfo>,
    pub auth_prompt: Option<&'a AuthPromptModalState>,
    pub snippets: Option<&'a SnippetsState>,
    pub palette: Option<&'a CommandPaletteState>,
    pub sftp: Option<&'a crate::tui::sftp::SftpModalState>,
    pub latencies: Option<&'a HashMap<usize, u32>>,
    pub tunnels: Option<&'a TunnelModalState>,
    pub config_menu: Option<&'a ConfigMenuState>,
}
