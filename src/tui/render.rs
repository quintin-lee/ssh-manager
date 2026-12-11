use crate::config::model::{ConfigFile, Node};
use crate::config::secret::is_secret_reference;
use crate::error::VERSION;
use crate::history::HistoryEntry;
use crate::probe::{resolve_probe_target, ProbeStatus};
use crate::ssh::jump::resolve_jump_chain;
use crate::tui::filter::{collect_group_counts, highlight_byte_ranges, SortMode, VisibleNode};
use crate::tui::form::{FormField, NodeFormState};
use crate::tui::input::{clamp_char_boundary, TextInput};
use crate::tui::session::{SessionManager, SplitMode, SplitPane, TabStatus, WorkspaceFocus};
use crate::tui::terminal::render_term_screen;
use crate::tui::theme::{ThemePalette, THEME_NAMES};
use crate::tui::tree::{visible_node_at_row, TreeRow};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;
use std::collections::HashMap;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceLayout {
    pub total_width: u16,
    pub sidebar: Option<Rect>,
    pub sidebar_inner: Option<Rect>,
    pub right: Rect,
    pub tab_bar: Option<Rect>,
    pub primary_pane: Option<Rect>,
    pub secondary_pane: Option<Rect>,
    /// `(x_start, x_end_exclusive, tab_idx)` where `None` is `0:详情`.
    pub tab_hitboxes: Vec<(u16, u16, Option<usize>)>,
}

pub const SIDEBAR_WIDTH_MIN_PCT: u16 = 15;
pub const SIDEBAR_WIDTH_MAX_PCT: u16 = 65;
pub const SIDEBAR_WIDTH_DEFAULT_PCT: u16 = 34;

/// Compute the left sidebar width in terminal columns while guaranteeing usable panes on both sides.
pub fn compute_sidebar_width(total_width: u16, sidebar_width_pct: u16) -> u16 {
    let min_w = 22u16;
    let max_w = total_width.saturating_sub(36).max(min_w);
    let pct = u32::from(sidebar_width_pct.clamp(SIDEBAR_WIDTH_MIN_PCT, SIDEBAR_WIDTH_MAX_PCT));
    (((u32::from(total_width) * pct) / 100) as u16).clamp(min_w, max_w)
}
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
}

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

#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub keywords: &'static str,
    pub action: PaletteAction,
}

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
                    label: "连接选中节点（智能聚焦或新建标签）",
                    shortcut: "Enter",
                    keywords: "connect open tab session ssh lianjie",
                    action: PaletteAction::ConnectSelected,
                },
                PaletteItem {
                    label: "强制新开独立会话标签页",
                    shortcut: "Shift+Enter",
                    keywords: "new tab connect split session",
                    action: PaletteAction::ConnectNewTabSelected,
                },
                PaletteItem {
                    label: "打开 SFTP 双栏文件管理器 (Xftp)",
                    shortcut: "F11 / Alt+F",
                    keywords: "sftp file transfer upload download xftp wenjian",
                    action: PaletteAction::OpenSftp,
                },
                PaletteItem {
                    label: "打开常用命令片段 (Snippets)",
                    shortcut: "F9 / Alt+S",
                    keywords: "snippets commands template pianduan",
                    action: PaletteAction::OpenSnippets,
                },
                PaletteItem {
                    label: "端口转发隧道管理 (L/D/R)",
                    shortcut: "Alt+T",
                    keywords: "tunnel forward port proxy socks suidao duankouzhuanfa",
                    action: PaletteAction::OpenTunnels,
                },
                PaletteItem {
                    label: "切换分屏模式 (单屏/左右/上下)",
                    shortcut: "F3 / Ctrl+\\",
                    keywords: "split pane layout window",
                    action: PaletteAction::ToggleSplitMode,
                },
                PaletteItem {
                    label: "互换分屏左右/上下窗格",
                    shortcut: "Alt+X",
                    keywords: "swap exchange split pane",
                    action: PaletteAction::SwapSplitPanes,
                },
                PaletteItem {
                    label: "显示/隐藏或聚焦左侧会话树",
                    shortcut: "F2 / Ctrl+B",
                    keywords: "sidebar tree focus toggle",
                    action: PaletteAction::ToggleSidebar,
                },
                PaletteItem {
                    label: "加宽左侧会话树",
                    shortcut: "> / Alt+=",
                    keywords: "sidebar widen resize width bigger",
                    action: PaletteAction::WidenSidebar,
                },
                PaletteItem {
                    label: "收窄左侧会话树",
                    shortcut: "< / Alt+-",
                    keywords: "sidebar narrow shrink resize width smaller",
                    action: PaletteAction::NarrowSidebar,
                },
                PaletteItem {
                    label: "重置左侧会话树宽度 (34%)",
                    shortcut: "0",
                    keywords: "sidebar reset default width",
                    action: PaletteAction::ResetSidebarWidth,
                },
                PaletteItem {
                    label: "打开/关闭多节点命令广播栏",
                    shortcut: "F6 / Alt+B",
                    keywords: "broadcast compose multi command",
                    action: PaletteAction::ToggleComposeBar,
                },
                PaletteItem {
                    label: "切换终端鼠标捕获（支持原生划词）",
                    shortcut: "Alt+M",
                    keywords: "mouse wheel copy select toggle",
                    action: PaletteAction::ToggleMouseCapture,
                },
                PaletteItem {
                    label: "进入终端选区复制模式",
                    shortcut: "F8 / Alt+V",
                    keywords: "copy selection terminal yank",
                    action: PaletteAction::ToggleCopyMode,
                },
                PaletteItem {
                    label: "保存当前终端会话日志",
                    shortcut: "F10",
                    keywords: "save log export terminal",
                    action: PaletteAction::SaveTerminalLog,
                },
                PaletteItem {
                    label: "重新连接当前标签页会话",
                    shortcut: "Alt+R / Enter",
                    keywords: "reconnect retry session tab chonglian",
                    action: PaletteAction::ReconnectTab,
                },
                PaletteItem {
                    label: "开启/关闭当前标签页断线自动重连",
                    shortcut: "",
                    keywords: "auto reconnect keepalive backoff zidongchonglian",
                    action: PaletteAction::ToggleAutoReconnect,
                },
                PaletteItem {
                    label: "添加新 SSH 节点",
                    shortcut: "a",
                    keywords: "add new host node create",
                    action: PaletteAction::AddNode,
                },
                PaletteItem {
                    label: "编辑当前选中节点",
                    shortcut: "e",
                    keywords: "edit modify node config",
                    action: PaletteAction::EditSelected,
                },
                PaletteItem {
                    label: "克隆当前选中节点",
                    shortcut: "c",
                    keywords: "clone duplicate copy node",
                    action: PaletteAction::CloneSelected,
                },
                PaletteItem {
                    label: "预览选中节点连接信息与跳板链",
                    shortcut: "p",
                    keywords: "preview info jump probe",
                    action: PaletteAction::PreviewSelected,
                },
                PaletteItem {
                    label: "立即刷新所有节点探活状态",
                    shortcut: "F5",
                    keywords: "probe refresh ping tcp health",
                    action: PaletteAction::RefreshProbe,
                },
                PaletteItem {
                    label: "查看最近连接历史",
                    shortcut: "r",
                    keywords: "history recent reconnect",
                    action: PaletteAction::OpenHistory,
                },
                PaletteItem {
                    label: "切换配色主题 (12套)",
                    shortcut: "t",
                    keywords: "theme color palette dark light",
                    action: PaletteAction::OpenThemePicker,
                },
                PaletteItem {
                    label: "导出配置 (Base64 / YAML / SSH Config)",
                    shortcut: "Shift+E",
                    keywords: "export yaml ssh base64",
                    action: PaletteAction::ExportConfig,
                },
                PaletteItem {
                    label: "导入配置 (~/.ssh/config / YAML / Base64)",
                    shortcut: "Shift+I",
                    keywords: "import ssh config yaml base64",
                    action: PaletteAction::ImportConfig,
                },
                PaletteItem {
                    label: "打开快捷键指南",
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

#[derive(Debug, Clone)]
pub struct AuthPromptModalState {
    pub kind: AuthPromptKind,
    pub input: TextInput,
    pub reveal_secret: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandSnippet {
    pub title: String,
    pub command: String,
    #[serde(skip, default)]
    pub builtin: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SnippetAddDraft {
    pub title: TextInput,
    pub command: TextInput,
    pub editing_command: bool,
}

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

#[derive(Debug, Clone)]
pub struct IoPromptState {
    pub title: String,
    pub prompt: String,
    pub input: String,
    pub input_cursor: usize,
    pub output_preview: Option<String>,
    pub mode: IoInputMode,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelRow {
    pub raw_rule: String,
    pub rule: crate::ssh::TunnelRule,
    pub active_id: Option<usize>,
    pub listen_display: String,
    pub target_display: String,
    pub in_config: bool,
}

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
        active: &[crate::tui::session::ActiveTunnelInfo],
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
    pub connecting: Option<&'a super::ConnectingInfo>,
    pub auth_prompt: Option<&'a AuthPromptModalState>,
    pub snippets: Option<&'a SnippetsState>,
    pub palette: Option<&'a CommandPaletteState>,
    pub sftp: Option<&'a crate::tui::sftp::SftpModalState>,
    pub latencies: Option<&'a HashMap<usize, u32>>,
    pub tunnels: Option<&'a TunnelModalState>,
}

pub fn truncate_display_width(s: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    if max_width <= 3 {
        let mut out = String::new();
        let mut w = 0;
        for ch in s.chars() {
            let cw = ch.width().unwrap_or(0);
            if w + cw > max_width {
                break;
            }
            out.push(ch);
            w += cw;
        }
        return out;
    }
    let target = max_width - 3;
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > target {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push_str("...");
    out
}

pub fn pad_to_display_width(s: &str, width: usize) -> String {
    let trunc = truncate_display_width(s, width);
    let cur = UnicodeWidthStr::width(trunc.as_str());
    if cur >= width {
        trunc
    } else {
        format!("{trunc}{}", " ".repeat(width - cur))
    }
}

pub fn format_relative_time(ts: i64, now_ts: i64) -> String {
    if ts <= 0 || now_ts <= ts {
        return "刚刚".to_string();
    }
    let diff = now_ts - ts;
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{}分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{}小时前", diff / 3600)
    } else if diff < 86_400 * 30 {
        format!("{}天前", diff / 86_400)
    } else {
        format!("{}个月前", diff / (86_400 * 30))
    }
}

pub(crate) fn text_with_cursor_spans<'a>(
    value: &str,
    cursor: usize,
    text_style: Style,
    cursor_bg: Color,
    cursor_fg: Color,
) -> Vec<Span<'a>> {
    let idx = clamp_char_boundary(value, cursor);
    let (before, rest) = value.split_at(idx);
    let mut spans = Vec::new();
    if !before.is_empty() {
        spans.push(Span::styled(before.to_string(), text_style));
    }
    if let Some(ch) = rest.chars().next() {
        let ch_len = ch.len_utf8();
        spans.push(Span::styled(
            ch.to_string(),
            Style::default()
                .fg(cursor_fg)
                .bg(cursor_bg)
                .add_modifier(Modifier::BOLD),
        ));
        let after = &rest[ch_len..];
        if !after.is_empty() {
            spans.push(Span::styled(after.to_string(), text_style));
        }
    } else {
        spans.push(Span::styled(
            "█",
            Style::default()
                .fg(cursor_bg)
                .bg(text_style.bg.unwrap_or(Color::Reset)),
        ));
    }
    spans
}

fn highlighted_spans<'a>(
    text: &str,
    filter_key: &str,
    base_style: Style,
    hl_style: Style,
) -> Vec<Span<'a>> {
    let ranges = highlight_byte_ranges(text, filter_key);
    if ranges.is_empty() {
        return vec![Span::styled(text.to_string(), base_style)];
    }
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    for (s, e) in ranges {
        if s > cursor {
            spans.push(Span::styled(text[cursor..s].to_string(), base_style));
        }
        spans.push(Span::styled(text[s..e].to_string(), hl_style));
        cursor = e;
    }
    if cursor < text.len() {
        spans.push(Span::styled(text[cursor..].to_string(), base_style));
    }
    spans
}

pub(crate) fn centered_rect_bounded(
    percent_x: u16,
    percent_y: u16,
    min_w: u16,
    max_w: u16,
    min_h: u16,
    max_h: u16,
    area: Rect,
) -> Rect {
    let target_w = ((area.width as u32 * percent_x as u32) / 100) as u16;
    let target_h = ((area.height as u32 * percent_y as u32) / 100) as u16;
    let w = target_w.clamp(min_w.min(area.width), max_w.min(area.width));
    let h = target_h.clamp(min_h.min(area.height), max_h.min(area.height));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub(crate) fn modal_block<'a>(title: &'a str, theme: &ThemePalette) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent).bg(theme.surface))
        .style(Style::default().bg(theme.surface).fg(theme.white))
        .padding(Padding::new(2, 2, 1, 1))
        .title(Span::styled(
            format!(" {title} "),
            Style::default()
                .fg(theme.bold)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        ))
}

pub(crate) fn keycap_spans<'a>(key: &str, label: &str, theme: &ThemePalette) -> Vec<Span<'a>> {
    let mut out = vec![Span::styled(
        format!(" {key} "),
        Style::default()
            .fg(theme.bold)
            .bg(theme.badge_bg)
            .add_modifier(Modifier::BOLD),
    )];
    if !label.is_empty() {
        out.push(Span::styled(
            format!(" {label} "),
            Style::default().fg(theme.muted),
        ));
    }
    out
}

fn format_probe_status_text(status: ProbeStatus, latency_ms: Option<u32>) -> String {
    match status {
        ProbeStatus::Up => match latency_ms {
            Some(ms) => format!("在线 (Up · {ms}ms)"),
            None => "在线 (Up)".to_string(),
        },
        ProbeStatus::Down => "不可达 (Down)".to_string(),
        ProbeStatus::Checking => "探测中...".to_string(),
        ProbeStatus::Disabled => "已禁用探活".to_string(),
    }
}

fn status_symbol_and_color(status: ProbeStatus, theme: &ThemePalette) -> (&'static str, Color) {
    match status {
        ProbeStatus::Up => ("●", theme.green),
        ProbeStatus::Down => ("●", theme.red),
        ProbeStatus::Checking => ("◌", theme.yellow),
        ProbeStatus::Disabled => ("○", theme.muted),
    }
}

pub fn compute_terminal_pane_sizes(
    area: Rect,
    sidebar_visible: bool,
    sidebar_width_pct: u16,
    split_mode: SplitMode,
    tab_count: usize,
) -> ((u16, u16), Option<(u16, u16)>) {
    let body_h = area.height.saturating_sub(6);
    let right_w = if area.width >= 90 && sidebar_visible {
        let sidebar_w = compute_sidebar_width(area.width, sidebar_width_pct);
        area.width.saturating_sub(sidebar_w)
    } else {
        area.width
    };
    let term_h = body_h.saturating_sub(1);
    if split_mode == SplitMode::Single || tab_count < 2 {
        return (
            (
                right_w.saturating_sub(2).max(10),
                term_h.saturating_sub(2).max(4),
            ),
            None,
        );
    }
    match split_mode {
        SplitMode::Single => (
            (
                right_w.saturating_sub(2).max(10),
                term_h.saturating_sub(2).max(4),
            ),
            None,
        ),
        SplitMode::Horizontal => {
            let left_w = right_w / 2;
            let sec_w = right_w.saturating_sub(left_w);
            (
                (
                    left_w.saturating_sub(2).max(10),
                    term_h.saturating_sub(2).max(4),
                ),
                Some((
                    sec_w.saturating_sub(2).max(10),
                    term_h.saturating_sub(2).max(4),
                )),
            )
        }
        SplitMode::Vertical => {
            let top_h = term_h / 2;
            let bot_h = term_h.saturating_sub(top_h);
            (
                (
                    right_w.saturating_sub(2).max(10),
                    top_h.saturating_sub(2).max(4),
                ),
                Some((
                    right_w.saturating_sub(2).max(10),
                    bot_h.saturating_sub(2).max(4),
                )),
            )
        }
    }
}

pub fn compute_workspace_layout(
    area: Rect,
    sidebar_visible: bool,
    sidebar_width_pct: u16,
    sessions: Option<&SessionManager>,
) -> WorkspaceLayout {
    let mut out = WorkspaceLayout {
        total_width: area.width,
        ..WorkspaceLayout::default()
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(area);

    let has_open_tabs = sessions.is_some_and(|s| s.has_tabs());
    let right_area = if area.width >= 90 {
        if sidebar_visible {
            let sidebar_w = compute_sidebar_width(area.width, sidebar_width_pct);
            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(sidebar_w), Constraint::Min(36)])
                .split(chunks[1]);
            out.sidebar = Some(body[0]);
            out.sidebar_inner = Some(Rect {
                x: body[0].x.saturating_add(1),
                y: body[0].y.saturating_add(1),
                width: body[0].width.saturating_sub(2),
                height: body[0].height.saturating_sub(2),
            });
            body[1]
        } else {
            chunks[1]
        }
    } else if has_open_tabs && sessions.is_some_and(|s| !s.show_inspector) {
        chunks[1]
    } else {
        out.sidebar = Some(chunks[1]);
        out.sidebar_inner = Some(Rect {
            x: chunks[1].x.saturating_add(1),
            y: chunks[1].y.saturating_add(1),
            width: chunks[1].width.saturating_sub(2),
            height: chunks[1].height.saturating_sub(2),
        });
        chunks[1]
    };
    out.right = right_area;

    if let Some(sess) = sessions.filter(|s| s.has_tabs()) {
        let right_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(3)])
            .split(right_area);
        let tab_bar = right_chunks[0];
        out.tab_bar = Some(tab_bar);

        let mut x = tab_bar.x;
        let insp_w = UnicodeWidthStr::width(" 0:详情 ") as u16;
        out.tab_hitboxes.push((x, x.saturating_add(insp_w), None));
        x = x.saturating_add(insp_w).saturating_add(1);
        for (idx, tab) in sess.tabs.iter().enumerate() {
            let unread_mark = if tab.unread { "*" } else { "" };
            let label = format!(" {}: {}{} ", idx + 1, tab.node.name, unread_mark);
            // Leading space + status dot (1 col) + label
            let tab_w = 2u16.saturating_add(UnicodeWidthStr::width(label.as_str()) as u16);
            out.tab_hitboxes
                .push((x, x.saturating_add(tab_w), Some(idx)));
            x = x.saturating_add(tab_w).saturating_add(1);
        }

        if !sess.show_inspector && (area.width >= 90 || !sidebar_visible) {
            if sess.split_mode != SplitMode::Single && sess.tabs.len() >= 2 {
                let dir = match sess.split_mode {
                    SplitMode::Horizontal => Direction::Horizontal,
                    SplitMode::Vertical | SplitMode::Single => Direction::Vertical,
                };
                let panes = Layout::default()
                    .direction(dir)
                    .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(right_chunks[1]);
                out.primary_pane = Some(panes[0]);
                out.secondary_pane = Some(panes[1]);
            } else {
                out.primary_pane = Some(right_chunks[1]);
            }
        }
    }

    out
}

pub fn render_app(frame: &mut Frame<'_>, ctx: &RenderContext<'_>) {
    let area = frame.area();
    let theme = if ctx.view == AppView::ThemePicker {
        ThemePalette::by_name(THEME_NAMES[ctx.theme_cursor]).unwrap_or_else(|| ctx.theme.clone())
    } else {
        ctx.theme.clone()
    };

    // Paint base canvas background so every theme (including light) renders cleanly.
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(area);

    render_header(frame, chunks[0], ctx, &theme);
    let layout = compute_workspace_layout(
        area,
        ctx.sidebar_visible,
        ctx.sidebar_width_pct,
        ctx.sessions,
    );
    if area.width >= 90 {
        if let Some(sidebar_rect) = layout.sidebar {
            render_list(frame, sidebar_rect, ctx, &theme, true);
        }
        render_right_workspace(frame, layout.right, ctx, &theme);
    } else if ctx
        .sessions
        .is_some_and(|s| s.has_tabs() && !s.show_inspector)
    {
        render_right_workspace(frame, layout.right, ctx, &theme);
    } else if let Some(sidebar_rect) = layout.sidebar {
        render_list(frame, sidebar_rect, ctx, &theme, false);
    }
    render_footer(frame, chunks[2], ctx, &theme);

    if ctx.view != AppView::List {
        frame
            .buffer_mut()
            .set_style(area, Style::default().add_modifier(Modifier::DIM));
    }

    match ctx.view {
        AppView::List => {}
        AppView::Connecting => render_connecting_modal(frame, area, ctx, &theme),
        AppView::AuthPrompt => render_auth_prompt_modal(frame, area, ctx, &theme),
        AppView::Preview => render_preview_modal(frame, area, ctx, &theme),
        AppView::Help => render_help_modal(frame, area, &theme),
        AppView::History => render_history_modal(frame, area, ctx, &theme),
        AppView::ThemePicker => render_theme_modal(frame, area, ctx, &theme),
        AppView::Form => render_form_modal(frame, area, ctx, &theme),
        AppView::ExportMenu | AppView::ImportMenu => render_io_modal(frame, area, ctx, &theme),
        AppView::Snippets => render_snippets_modal(frame, area, ctx, &theme),
        AppView::CommandPalette => render_command_palette_modal(frame, area, ctx, &theme),
        AppView::Sftp => {
            if let Some(sftp) = ctx.sftp {
                crate::tui::sftp::render_sftp_modal(frame, area, sftp, &theme);
            }
        }
        AppView::Tunnels => render_tunnels_modal(frame, area, ctx, &theme),
    }
}

fn render_tunnels_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(74, 72, 58, 92, 14, 24, area);
    frame.render_widget(Clear, popup);

    let Some(state) = ctx.tunnels else {
        return;
    };

    let title = format!("端口转发隧道管理 — {}", state.node_name);
    let block = modal_block(&title, theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let bottom_h = if state.adding.is_some() || state.error.is_some() {
        4
    } else {
        2
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(bottom_h)])
        .split(inner);

    let items: Vec<ListItem<'_>> = if state.rows.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "  当前会话暂无隧道，按 a 新增规则 (例如 L:8080:127.0.0.1:80 / D:1080 / R:9000:127.0.0.1:3000)",
            Style::default().fg(theme.muted).bg(theme.surface),
        )))]
    } else {
        state
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let selected = i == state.cursor;
                let row_bg = if selected {
                    theme.sel_bg
                } else {
                    theme.surface
                };
                let (kind_lbl, _, _) = row.rule.describe();
                let (dot, dot_fg, status_lbl) = if row.active_id.is_some() {
                    ("●", theme.green, "运行中")
                } else {
                    ("○", theme.muted, "已停止")
                };
                let origin_tag = if row.in_config {
                    "[配置]"
                } else {
                    "[临时]"
                };
                let spans = vec![
                    Span::styled(
                        if selected { "▎ " } else { "  " },
                        Style::default().fg(theme.accent).bg(row_bg),
                    ),
                    Span::styled(
                        format!("{dot} {status_lbl} "),
                        Style::default().fg(dot_fg).bg(row_bg),
                    ),
                    Span::styled(
                        format!("{origin_tag} "),
                        Style::default()
                            .fg(if row.in_config {
                                theme.cyan
                            } else {
                                theme.muted
                            })
                            .bg(row_bg),
                    ),
                    Span::styled(
                        format!("[{kind_lbl}] "),
                        Style::default()
                            .fg(theme.yellow)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{} → {}", row.listen_display, row.target_display),
                        Style::default()
                            .fg(if selected { theme.bold } else { theme.white })
                            .bg(row_bg),
                    ),
                ];
                ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg))
            })
            .collect()
    };

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.surface)),
        chunks[0],
    );

    let mut bottom_lines = Vec::new();
    if let Some(input) = &state.adding {
        let mut add_spans = vec![Span::styled(
            " 新增规则 (L/D/R): ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )];
        add_spans.extend(text_with_cursor_spans(
            input.as_str(),
            input.clamped_cursor(),
            Style::default().fg(theme.bold),
            theme.accent,
            theme.bg,
        ));
        bottom_lines.push(Line::from(add_spans));
    }
    if let Some(err) = &state.error {
        bottom_lines.push(Line::from(Span::styled(
            format!(" ⚠ {err}"),
            Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
        )));
    }
    let mut hint_spans = Vec::new();
    if state.adding.is_some() {
        hint_spans.extend(keycap_spans("Enter", "创建并启动", theme));
        hint_spans.extend(keycap_spans("ESC", "取消输入", theme));
    } else {
        hint_spans.extend(keycap_spans("↑↓", "选择", theme));
        hint_spans.extend(keycap_spans("Enter/Space", "启停", theme));
        hint_spans.extend(keycap_spans("a", "新建", theme));
        hint_spans.extend(keycap_spans("s", "存/删配置", theme));
        hint_spans.extend(keycap_spans("d", "删除", theme));
        hint_spans.extend(keycap_spans("ESC", "关闭", theme));
    }
    bottom_lines.push(Line::from(hint_spans));
    frame.render_widget(
        Paragraph::new(bottom_lines).style(Style::default().bg(theme.surface)),
        chunks[1],
    );
}

fn render_command_palette_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(68, 70, 54, 88, 14, 24, area);
    frame.render_widget(Clear, popup);

    let block = modal_block("命令面板 (Command Palette)", theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(inner);

    let Some(state) = ctx.palette else {
        return;
    };

    let mut search_spans = vec![Span::styled(
        " ⌘ > ",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    if state.input.is_empty() {
        search_spans.extend(text_with_cursor_spans(
            "",
            0,
            Style::default().fg(theme.bold),
            theme.accent,
            theme.bg,
        ));
        search_spans.push(Span::styled(
            " 输入关键字检索操作 (如 split / snippet / width)...",
            Style::default().fg(theme.muted),
        ));
    } else {
        search_spans.extend(text_with_cursor_spans(
            state.input.as_str(),
            state.input.clamped_cursor(),
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
            theme.accent,
            theme.bg,
        ));
    }
    let search_box = Paragraph::new(Line::from(search_spans)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .style(Style::default().bg(theme.surface)),
    );
    frame.render_widget(search_box, chunks[0]);

    let filtered = state.filtered_indices();
    let max_rows = chunks[1].height as usize;
    let items: Vec<ListItem<'_>> = if filtered.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "  无匹配命令",
            Style::default().fg(theme.muted),
        )))]
    } else {
        let sel = state.cursor.min(filtered.len() - 1);
        let start = if max_rows > 0 && sel >= max_rows {
            sel - max_rows + 1
        } else {
            0
        };
        let end = (start + max_rows.max(1)).min(filtered.len());
        let label_w = (chunks[1].width as usize).saturating_sub(20).max(20);
        filtered[start..end]
            .iter()
            .enumerate()
            .map(|(rel, &idx)| {
                let abs_pos = start + rel;
                let item = &state.items[idx];
                let is_sel = abs_pos == sel;
                let row_bg = if is_sel { theme.sel_bg } else { theme.surface };
                let marker = if is_sel { "▎ " } else { "  " };
                let label_padded =
                    pad_to_display_width(&truncate_display_width(item.label, label_w), label_w);
                let spans = vec![
                    Span::styled(
                        marker,
                        Style::default()
                            .fg(theme.accent)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        label_padded,
                        Style::default()
                            .fg(if is_sel { theme.bold } else { theme.white })
                            .bg(row_bg),
                    ),
                    Span::styled(
                        format!(" [{}]", item.shortcut),
                        Style::default().fg(theme.cyan).bg(row_bg),
                    ),
                ];
                ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg))
            })
            .collect()
    };
    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.surface)),
        chunks[1],
    );

    let mut hints = keycap_spans("↑↓", "选择", theme);
    hints.extend(keycap_spans("Enter", "执行", theme));
    hints.extend(keycap_spans("ESC", "关闭", theme));
    frame.render_widget(
        Paragraph::new(vec![Line::from(""), Line::from(hints)])
            .style(Style::default().bg(theme.surface)),
        chunks[2],
    );
}

fn render_snippets_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(76, 76, 58, 92, 16, 24, area);
    frame.render_widget(Clear, popup);

    let block = modal_block("常用命令片段 (Snippets)", theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let filtered = ctx
        .snippets
        .map(SnippetsState::filtered_indices)
        .unwrap_or_default();
    let items: Vec<ListItem<'_>> = if let Some(state) = ctx.snippets {
        if filtered.is_empty() {
            let empty_msg = if state.items.is_empty() {
                "暂无可用命令片段"
            } else {
                "无匹配命令片段（按 ESC 清除过滤）"
            };
            vec![ListItem::new(Line::from(Span::styled(
                empty_msg,
                Style::default().fg(theme.muted),
            )))]
        } else {
            let sel_pos = state.cursor.min(filtered.len() - 1);
            filtered
                .iter()
                .enumerate()
                .map(|(vis_idx, &item_idx)| {
                    let snip = &state.items[item_idx];
                    let is_sel = vis_idx == sel_pos;
                    let row_bg = if is_sel { theme.sel_bg } else { theme.surface };
                    let marker = if is_sel { "▎ " } else { "  " };
                    let tag = if snip.builtin {
                        "[内置] "
                    } else {
                        "[自定] "
                    };
                    let tag_color = if snip.builtin {
                        theme.muted
                    } else {
                        theme.green
                    };
                    let title_w = pad_to_display_width(&snip.title, 16);
                    let spans = vec![
                        Span::styled(
                            marker,
                            Style::default()
                                .fg(theme.accent)
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(tag, Style::default().fg(tag_color).bg(row_bg)),
                        Span::styled(
                            title_w,
                            Style::default()
                                .fg(theme.cyan)
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" │ ", Style::default().fg(theme.border).bg(row_bg)),
                        Span::styled(
                            snip.command.clone(),
                            Style::default().fg(theme.white).bg(row_bg),
                        ),
                    ];
                    ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg))
                })
                .collect()
        }
    } else {
        Vec::new()
    };

    let show_search = ctx
        .snippets
        .is_some_and(|s| s.searching || !s.filter.is_empty());
    let adding = ctx.snippets.and_then(|s| s.adding.as_ref());
    let search_h = if show_search { 2 } else { 0 };
    let bottom_h = if adding.is_some() { 5 } else { 2 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(search_h),
            Constraint::Min(4),
            Constraint::Length(bottom_h),
        ])
        .split(inner);

    if show_search {
        if let Some(state) = ctx.snippets {
            let mut spans = vec![Span::styled(
                " / 过滤: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )];
            if state.searching {
                spans.extend(text_with_cursor_spans(
                    state.filter.as_str(),
                    state.filter.clamped_cursor(),
                    Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                    theme.accent,
                    theme.bg,
                ));
            } else {
                spans.push(Span::styled(
                    state.filter.as_str().to_string(),
                    Style::default().fg(theme.white),
                ));
            }
            spans.push(Span::styled(
                format!("  ({}/{})", filtered.len(), state.items.len()),
                Style::default().fg(theme.muted),
            ));
            frame.render_widget(
                Paragraph::new(vec![Line::from(spans), Line::from("")])
                    .style(Style::default().bg(theme.surface)),
                chunks[0],
            );
        }
    }

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.surface)),
        chunks[1],
    );

    if let Some(draft) = adding {
        let mut lines = vec![Line::from(Span::styled(
            "新增自定义片段:",
            Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD),
        ))];
        let title_mark = if !draft.editing_command { "▎ " } else { "  " };
        let cmd_mark = if draft.editing_command { "▎ " } else { "  " };
        let mut title_spans = vec![Span::styled(
            format!("{title_mark}名称: "),
            Style::default().fg(theme.cyan),
        )];
        if !draft.editing_command {
            title_spans.extend(text_with_cursor_spans(
                draft.title.as_str(),
                draft.title.clamped_cursor(),
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                theme.accent,
                theme.bg,
            ));
        } else {
            title_spans.push(Span::styled(
                draft.title.as_str().to_string(),
                Style::default().fg(theme.bold),
            ));
        }
        lines.push(Line::from(title_spans));

        let mut cmd_spans = vec![Span::styled(
            format!("{cmd_mark}命令: "),
            Style::default().fg(theme.cyan),
        )];
        if draft.editing_command {
            cmd_spans.extend(text_with_cursor_spans(
                draft.command.as_str(),
                draft.command.clamped_cursor(),
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                theme.accent,
                theme.bg,
            ));
        } else {
            cmd_spans.push(Span::styled(
                draft.command.as_str().to_string(),
                Style::default().fg(theme.bold),
            ));
        }
        lines.push(Line::from(cmd_spans));
        lines.push(Line::from(""));
        let mut hints = keycap_spans("Tab", "切字段", theme);
        hints.extend(keycap_spans("Enter", "下一步/保存", theme));
        hints.extend(keycap_spans("ESC", "取消", theme));
        lines.push(Line::from(hints));
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().bg(theme.surface)),
            chunks[2],
        );
    } else {
        let mut hints = keycap_spans("↑↓", "选择", theme);
        hints.extend(keycap_spans("/", "搜索", theme));
        hints.extend(keycap_spans("Enter", "发Tab", theme));
        hints.extend(keycap_spans("b", "广播", theme));
        hints.extend(keycap_spans("Tab", "广播栏", theme));
        hints.extend(keycap_spans("a/d", "增删", theme));
        hints.extend(keycap_spans("ESC", "关闭", theme));
        frame.render_widget(
            Paragraph::new(vec![Line::from(""), Line::from(hints)])
                .style(Style::default().bg(theme.surface)),
            chunks[2],
        );
    }
}

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn spinner_for(started_at: std::time::Instant) -> &'static str {
    let idx = ((started_at.elapsed().as_millis() / 100) as usize) % SPINNER_FRAMES.len();
    SPINNER_FRAMES[idx]
}

fn render_auth_prompt_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let Some(prompt_state) = ctx.auth_prompt else {
        return;
    };
    let popup = centered_rect_bounded(72, 48, 52, 86, 11, 16, area);
    frame.render_widget(Clear, popup);

    let (title, lines) = match &prompt_state.kind {
        AuthPromptKind::ConfirmHostKey {
            host,
            port,
            key_type,
            fingerprint,
        } => {
            let mut hints = keycap_spans("y/Enter", "信任并保存", theme);
            hints.extend(keycap_spans("n/ESC", "拒绝断开", theme));
            (
                "主机密钥确认 (TOFU)",
                vec![
                    Line::from(Span::styled(
                        format!("首次连接到 {host}:{port}，无法自动验证服务器真实性。"),
                        Style::default()
                            .fg(theme.yellow)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    kv_line("密钥类型", key_type, theme.cyan, theme),
                    kv_line("SHA256 指纹", fingerprint, theme.bold, theme),
                    Line::from(""),
                    Line::from(hints),
                ],
            )
        }
        AuthPromptKind::Secret { prompt } | AuthPromptKind::Text { prompt } => {
            let is_secret = matches!(prompt_state.kind, AuthPromptKind::Secret { .. });
            let input_style = Style::default()
                .fg(theme.bold)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD);
            let shown_text = if is_secret && !prompt_state.reveal_secret {
                "•".repeat(prompt_state.input.as_str().chars().count())
            } else {
                prompt_state.input.as_str().to_string()
            };
            let cursor = if is_secret && !prompt_state.reveal_secret {
                shown_text.len()
            } else {
                prompt_state.input.clamped_cursor()
            };

            let mut input_spans = vec![Span::styled(
                " ❯ ",
                Style::default().fg(theme.accent).bg(theme.badge_bg),
            )];
            input_spans.extend(text_with_cursor_spans(
                &shown_text,
                cursor,
                input_style,
                theme.accent,
                theme.bg,
            ));
            input_spans.push(Span::styled(" ", Style::default().bg(theme.badge_bg)));

            let mut hints = keycap_spans("Enter", "提交", theme);
            if is_secret {
                hints.extend(keycap_spans(
                    "Ctrl+T",
                    if prompt_state.reveal_secret {
                        "隐藏"
                    } else {
                        "显示"
                    },
                    theme,
                ));
            }
            hints.extend(keycap_spans("Ctrl+U", "清空", theme));
            hints.extend(keycap_spans("ESC", "取消", theme));

            (
                if is_secret {
                    "SSH 凭据输入"
                } else {
                    "SSH 交互认证"
                },
                vec![
                    Line::from(Span::styled(
                        prompt.clone(),
                        Style::default()
                            .fg(theme.yellow)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(input_spans),
                    Line::from(""),
                    Line::from(hints),
                ],
            )
        }
    };

    let block = modal_block(title, theme);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// 全屏"连接中..."覆盖层，连接期间保持 TUI 可见，不切回原始终端。
fn render_connecting_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let (title, spin, elapsed_secs) = match ctx.connecting {
        Some(c) => (
            format!(
                "正在连接: {} ({}:{})",
                c.node.name, c.node.host, c.node.port
            ),
            spinner_for(c.started_at),
            c.started_at.elapsed().as_secs(),
        ),
        None => ("正在连接...".to_string(), SPINNER_FRAMES[0], 0),
    };
    let text = vec![
        ratatui::text::Line::from(""),
        ratatui::text::Line::from(Span::styled(
            format!("{spin}  {title}"),
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        )),
        ratatui::text::Line::from(""),
        ratatui::text::Line::from(Span::styled(
            format!("正在建立 SSH 连接并完成认证 ({elapsed_secs}s)…"),
            Style::default().fg(theme.muted),
        )),
        ratatui::text::Line::from(""),
        ratatui::text::Line::from(keycap_spans("ESC", "取消连接", theme)),
    ];
    let block = Block::default()
        .title(Span::styled("SSH 连接", Style::default().fg(theme.bold)))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .style(Style::default().bg(theme.bg));
    let paragraph = Paragraph::new(text)
        .block(block)
        .alignment(ratatui::layout::Alignment::Center)
        .wrap(Wrap { trim: true });
    let popup_area = centered_rect(area, 54, 32);
    frame.render_widget(Clear, popup_area);
    frame.render_widget(paragraph, popup_area);
}

/// 在给定区域内居中计算一个子矩形。
fn centered_rect(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let popup_w = (area.width as u32 * percent_x as u32 / 100).clamp(20, area.width.into()) as u16;
    let popup_h = (area.height as u32 * percent_y as u32 / 100).clamp(5, area.height.into()) as u16;
    let left = (area.width - popup_w) / 2;
    let top = (area.height - popup_h) / 2;
    Rect::new(left, top, popup_w, popup_h)
}

fn render_header(frame: &mut Frame<'_>, area: Rect, ctx: &RenderContext<'_>, theme: &ThemePalette) {
    let up_count = ctx
        .visible
        .iter()
        .filter(|v| ctx.statuses.get(&v.original_id) == Some(&ProbeStatus::Up))
        .count();

    let mode_tag = if ctx.delete_mode {
        Span::styled(
            " 删除模式: Enter删除 · d退出 ",
            Style::default()
                .fg(theme.bold)
                .bg(theme.del_bg)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(" ⇅ {} ", ctx.sort_mode.label()),
            Style::default().fg(theme.cyan).bg(theme.badge_bg),
        )
    };

    let mut title_spans = vec![
        Span::styled(
            format!(" ◆ SSH Manager v{VERSION} "),
            Style::default()
                .fg(theme.bold)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("{}/{}", ctx.visible.len(), ctx.total_nodes),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" 节点  ", Style::default().fg(theme.muted)),
        Span::styled(
            format!("● {up_count} 在线 "),
            Style::default().fg(theme.green),
        ),
        Span::raw(" "),
        mode_tag,
        Span::styled("  │ ", Style::default().fg(theme.border)),
    ];

    if ctx.searching {
        let search_style = Style::default()
            .fg(theme.bold)
            .bg(theme.sel_bg)
            .add_modifier(Modifier::BOLD);
        title_spans.push(Span::styled(
            " ⌕ 搜索: ",
            Style::default()
                .fg(theme.accent)
                .bg(theme.sel_bg)
                .add_modifier(Modifier::BOLD),
        ));
        title_spans.extend(text_with_cursor_spans(
            ctx.filter_key,
            ctx.filter_cursor,
            search_style,
            theme.accent,
            theme.bg,
        ));
        title_spans.push(Span::styled(" ", search_style));
    } else if ctx.filter_key.is_empty() {
        title_spans.push(Span::styled(
            " ⌕ 按 / 或 Ctrl+F 搜索 (#tag / @分组) ",
            Style::default().fg(theme.muted),
        ));
    } else {
        title_spans.push(Span::styled(
            format!(" ⌕ 过滤: {} (ESC清除 · /修改) ", ctx.filter_key),
            Style::default()
                .fg(theme.yellow)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let title_line = Line::from(title_spans);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(
            Style::default()
                .fg(if ctx.delete_mode {
                    theme.red
                } else {
                    theme.border
                })
                .bg(theme.surface),
        )
        .style(Style::default().bg(theme.surface))
        .title(Span::styled(
            format!(" {} ", ctx.config_path),
            Style::default().fg(theme.muted),
        ));
    frame.render_widget(Paragraph::new(title_line).block(block), area);
}

fn group_badge_color(group: &str, theme: &ThemePalette) -> Color {
    let palette = [
        theme.blue,
        theme.cyan,
        theme.magenta,
        theme.yellow,
        theme.green,
    ];
    let hash = group.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    });
    palette[hash % palette.len()]
}

fn build_list_group_title<'a>(
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
    max_width: usize,
) -> Line<'a> {
    let mut spans = vec![Span::styled(
        " 节点列表 ",
        Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
    )];

    let groups = collect_group_counts(&ctx.cfg.nodes);
    if groups.is_empty() {
        return Line::from(spans);
    }

    let mut used = UnicodeWidthStr::width(" 节点列表 ") + 2;
    let mut tabs: Vec<(Option<String>, String, bool)> = Vec::with_capacity(groups.len() + 1);
    tabs.push((
        None,
        format!("全部 {}", ctx.total_nodes),
        ctx.group_filter.is_none(),
    ));
    for (g, count) in &groups {
        let active = ctx.group_filter == Some(g.as_str());
        tabs.push((Some(g.clone()), format!("{g} {count}"), active));
    }

    spans.push(Span::styled("─ ", Style::default().fg(theme.border)));
    used += 2;

    for (idx, (_key, label, active)) in tabs.iter().enumerate() {
        let pill_text = format!(" {label} ");
        let pill_w = UnicodeWidthStr::width(pill_text.as_str()) + 1;
        if idx > 0 && !*active && used + pill_w + 2 > max_width {
            if used + 2 <= max_width {
                spans.push(Span::styled("… ", Style::default().fg(theme.muted)));
            }
            break;
        }
        let style = if *active {
            Style::default()
                .fg(theme.bg)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted).bg(theme.badge_bg)
        };
        spans.push(Span::styled(pill_text, style));
        spans.push(Span::styled(" ", Style::default().fg(theme.border)));
        used += pill_w;
    }

    Line::from(spans)
}

fn build_list_bottom_title<'a>(ctx: &RenderContext<'_>, theme: &ThemePalette) -> Line<'a> {
    let groups = collect_group_counts(&ctx.cfg.nodes);
    let mut spans = Vec::new();
    match ctx.tree_rows.get(ctx.selected_idx) {
        Some(TreeRow::GroupHeader {
            group,
            total,
            up_count,
            collapsed,
        }) => {
            let icon = if *collapsed { "▸" } else { "▾" };
            spans.push(Span::styled(
                format!(" {icon} {group} ({up_count}/{total} 在线) "),
                Style::default()
                    .fg(group_badge_color(group, theme))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        Some(TreeRow::Node { visible: v, .. }) => {
            let grp = &v.node.group;
            let mut grp_total = 0usize;
            let mut grp_up = 0usize;
            for (idx, n) in ctx.cfg.nodes.iter().enumerate() {
                if &n.group == grp {
                    grp_total += 1;
                    if ctx.statuses.get(&(idx + 1)) == Some(&ProbeStatus::Up) {
                        grp_up += 1;
                    }
                }
            }
            spans.push(Span::styled(
                format!(" 分组: {grp} ({grp_up}/{grp_total} 在线) "),
                Style::default()
                    .fg(group_badge_color(grp, theme))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        None => {
            spans.push(Span::styled(
                format!(" 共 {} 个分组 ", groups.len()),
                Style::default().fg(theme.muted),
            ));
        }
    }
    spans.push(Span::styled("│", Style::default().fg(theme.border)));
    spans.push(Span::styled(
        format!(" 主题: {} ", theme.label),
        Style::default().fg(theme.muted),
    ));
    Line::from(spans)
}

fn render_list(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
    compact_sidebar: bool,
) {
    let title_top = build_list_group_title(ctx, theme, area.width.saturating_sub(2) as usize);
    let title_bottom = build_list_bottom_title(ctx, theme);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border).bg(theme.bg))
        .style(Style::default().bg(theme.bg))
        .title(title_top)
        .title_bottom(title_bottom);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if ctx.tree_rows.is_empty() {
        let msg = if ctx.total_nodes == 0 {
            "暂无节点 — 按 'a' 添加节点，或使用 --import-ssh-config 导入"
        } else {
            "无匹配节点 — 按 ESC 清除过滤与分组筛选"
        };
        let p = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                format!("  {msg}"),
                Style::default().fg(theme.yellow),
            )),
        ])
        .style(Style::default().bg(theme.bg));
        frame.render_widget(p, inner);
        return;
    }

    let list_height = inner.height as usize;
    let start = ctx.scroll_offset.min(ctx.tree_rows.len().saturating_sub(1));
    let end = (start + list_height).min(ctx.tree_rows.len());

    let width = inner.width as usize;
    let name_w = if compact_sidebar {
        width.saturating_sub(15).max(8)
    } else {
        (width / 5).clamp(14, 24)
    };
    let group_w = (width / 6).clamp(12, 18);
    let addr_w = (width / 4).clamp(18, 28);

    let items: Vec<ListItem<'_>> = ctx.tree_rows[start..end]
        .iter()
        .enumerate()
        .map(|(rel_idx, row)| {
            let abs_idx = start + rel_idx;
            let selected = abs_idx == ctx.selected_idx;

            let row_bg = if selected {
                if ctx.delete_mode {
                    theme.del_bg
                } else {
                    theme.sel_bg
                }
            } else {
                theme.bg
            };
            let pill_bg = if selected { row_bg } else { theme.badge_bg };

            match row {
                TreeRow::GroupHeader {
                    group,
                    total,
                    up_count,
                    collapsed,
                } => {
                    let grp_bg = if selected { row_bg } else { theme.surface };
                    let arrow = if *collapsed { "▸" } else { "▾" };
                    let grp_color = group_badge_color(group, theme);
                    let spans = vec![
                        Span::styled(
                            if selected { "▎ " } else { "  " },
                            Style::default()
                                .fg(theme.accent)
                                .bg(grp_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{arrow} "),
                            Style::default()
                                .fg(grp_color)
                                .bg(grp_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            group.clone(),
                            Style::default()
                                .fg(if selected { theme.bold } else { grp_color })
                                .bg(grp_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" ({total})"),
                            Style::default().fg(theme.muted).bg(grp_bg),
                        ),
                        Span::styled(
                            format!("  ● {up_count}"),
                            Style::default()
                                .fg(if *up_count > 0 {
                                    theme.green
                                } else {
                                    theme.muted
                                })
                                .bg(grp_bg),
                        ),
                    ];
                    ListItem::new(Line::from(spans)).style(Style::default().bg(grp_bg))
                }
                TreeRow::Node {
                    visible: v,
                    shortcut_num,
                    in_tree_group,
                    is_last_in_group,
                } => {
                    let status = ctx
                        .statuses
                        .get(&v.original_id)
                        .copied()
                        .unwrap_or(ProbeStatus::Checking);
                    let (dot, dot_color) = status_symbol_and_color(status, theme);
                    let shortcut = shortcut_num
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| " ".to_string());

                    let base_fg = if selected { theme.bold } else { theme.white };
                    let mut base_style = Style::default().fg(base_fg).bg(row_bg);
                    if selected {
                        base_style = base_style.add_modifier(Modifier::BOLD);
                    }
                    let hl_style = Style::default()
                        .fg(theme.yellow)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);

                    let branch = if *in_tree_group {
                        if *is_last_in_group {
                            "└ "
                        } else {
                            "├ "
                        }
                    } else {
                        ""
                    };
                    let lead_marker = if selected { "▎" } else { " " };
                    let auth_badge = match v.node.auth_type {
                        crate::config::model::AuthType::Key => " KEY ",
                        crate::config::model::AuthType::Pass => " PWD ",
                    };

                    let mut spans = vec![
                        Span::styled(
                            format!("{lead_marker} {branch}"),
                            Style::default()
                                .fg(if selected {
                                    if ctx.delete_mode {
                                        theme.red
                                    } else {
                                        theme.accent
                                    }
                                } else {
                                    theme.border
                                })
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{shortcut} "),
                            Style::default()
                                .fg(if selected { theme.cyan } else { theme.muted })
                                .bg(row_bg),
                        ),
                        Span::styled(format!("{dot} "), Style::default().fg(dot_color).bg(row_bg)),
                    ];

                    let active_tab_num = ctx
                        .sessions
                        .and_then(|s| s.find_active_tab_for_node(&v.node))
                        .map(|i| i + 1);
                    let row_name_w = if compact_sidebar && active_tab_num.is_some() {
                        name_w.saturating_sub(5).max(8)
                    } else {
                        name_w
                    };
                    let display_name = truncate_display_width(&v.node.name, row_name_w);
                    let name_padded = pad_to_display_width(&display_name, row_name_w);
                    spans.extend(highlighted_spans(
                        &name_padded,
                        ctx.filter_key,
                        base_style,
                        hl_style,
                    ));

                    if compact_sidebar {
                        spans.push(Span::styled(" ", base_style));
                        spans.push(Span::styled(
                            auth_badge,
                            Style::default().fg(theme.magenta).bg(pill_bg),
                        ));
                        if let Some(t_num) = active_tab_num {
                            spans.push(Span::styled(
                                format!(" [T{t_num}]"),
                                Style::default()
                                    .fg(theme.accent)
                                    .bg(row_bg)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                    } else {
                        let group_tag = format!(
                            "[{}]",
                            truncate_display_width(&v.node.group, group_w.saturating_sub(2))
                        );
                        let group_padded = pad_to_display_width(&group_tag, group_w);
                        let mut group_style = Style::default()
                            .fg(group_badge_color(&v.node.group, theme))
                            .bg(pill_bg);
                        if selected {
                            group_style = group_style.add_modifier(Modifier::BOLD);
                        }
                        let addr_str = format!("{}@{}:{}", v.node.user, v.node.host, v.node.port);
                        let addr_padded = pad_to_display_width(&addr_str, addr_w);

                        spans.push(Span::styled(" ", base_style));
                        spans.push(Span::styled(group_padded, group_style));
                        spans.push(Span::styled(" ", base_style));
                        spans.extend(highlighted_spans(
                            &addr_padded,
                            ctx.filter_key,
                            Style::default().fg(theme.green).bg(row_bg),
                            hl_style,
                        ));
                        spans.push(Span::styled(" ", base_style));
                        spans.push(Span::styled(
                            auth_badge,
                            Style::default().fg(theme.magenta).bg(pill_bg),
                        ));

                        if let Some(jump) = v.node.jump.as_deref().filter(|s| !s.is_empty()) {
                            spans.push(Span::styled(
                                format!(" ↦ {jump}"),
                                Style::default().fg(theme.yellow).bg(row_bg),
                            ));
                        }
                        if let Some(t_num) = active_tab_num {
                            spans.push(Span::styled(
                                format!(" [T{t_num}]"),
                                Style::default()
                                    .fg(theme.accent)
                                    .bg(row_bg)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                        for tag in v
                            .node
                            .tags
                            .split(',')
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                        {
                            spans.push(Span::styled(" ", base_style));
                            spans.push(Span::styled(
                                format!(" #{tag} "),
                                Style::default().fg(theme.cyan).bg(pill_bg),
                            ));
                        }
                    }

                    ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg))
                }
            }
        })
        .collect();

    frame.render_widget(List::new(items).style(Style::default().bg(theme.bg)), inner);

    if ctx.tree_rows.len() > list_height {
        let mut sb_state = ScrollbarState::new(ctx.tree_rows.len()).position(ctx.selected_idx);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .thumb_style(Style::default().fg(theme.accent))
                .track_style(Style::default().fg(theme.border)),
            inner,
            &mut sb_state,
        );
    }
}

fn render_right_workspace(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let Some(sessions) = ctx.sessions.filter(|s| s.has_tabs()) else {
        render_inspector(frame, area, ctx, theme);
        return;
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(area);

    render_tab_bar(frame, chunks[0], sessions, theme);

    if sessions.show_inspector {
        render_inspector(frame, chunks[1], ctx, theme);
        return;
    }

    let term_focused = sessions.focus == WorkspaceFocus::Terminal && ctx.view == AppView::List;
    if sessions.split_mode != SplitMode::Single && sessions.tabs.len() >= 2 {
        let dir = match sessions.split_mode {
            SplitMode::Horizontal => Direction::Horizontal,
            SplitMode::Vertical | SplitMode::Single => Direction::Vertical,
        };
        let panes = Layout::default()
            .direction(dir)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(chunks[1]);
        let primary_idx = sessions.active_tab.min(sessions.tabs.len() - 1);
        let sec_idx = sessions.secondary_tab.min(sessions.tabs.len() - 1);
        render_terminal_pane(
            frame,
            panes[0],
            &sessions.tabs[primary_idx],
            term_focused && sessions.active_pane == SplitPane::Primary,
            "P1",
            theme,
        );
        render_terminal_pane(
            frame,
            panes[1],
            &sessions.tabs[sec_idx],
            term_focused && sessions.active_pane == SplitPane::Secondary,
            "P2",
            theme,
        );
    } else {
        let primary_idx = sessions.active_tab.min(sessions.tabs.len() - 1);
        render_terminal_pane(
            frame,
            chunks[1],
            &sessions.tabs[primary_idx],
            term_focused,
            "Tab",
            theme,
        );
    }
}

fn render_tab_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    sessions: &SessionManager,
    theme: &ThemePalette,
) {
    let mut spans = Vec::new();
    let focused_idx = sessions.focused_tab_index();
    let sec_idx = if sessions.split_mode != SplitMode::Single && sessions.tabs.len() >= 2 {
        Some(sessions.secondary_tab.min(sessions.tabs.len() - 1))
    } else {
        None
    };

    let insp_style = if sessions.show_inspector {
        Style::default()
            .fg(theme.bg)
            .bg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted).bg(theme.badge_bg)
    };
    spans.push(Span::styled(" 0:详情 ", insp_style));
    spans.push(Span::styled(" ", Style::default().bg(theme.surface)));

    for (idx, tab) in sessions.tabs.iter().enumerate() {
        let is_focused = !sessions.show_inspector && focused_idx == Some(idx);
        let is_visible =
            !sessions.show_inspector && (sessions.active_tab == idx || sec_idx == Some(idx));
        let (status_dot, dot_color) = match &tab.status {
            TabStatus::Connecting => (
                tab.connecting_since
                    .map(spinner_for)
                    .unwrap_or(SPINNER_FRAMES[0]),
                theme.yellow,
            ),
            TabStatus::Active => ("●", theme.green),
            TabStatus::Exited(0) => ("○", theme.muted),
            TabStatus::Exited(_) | TabStatus::Error(_) => ("●", theme.red),
        };
        let unread_mark = if tab.unread { "*" } else { "" };
        let tab_bg = if is_focused {
            theme.accent
        } else if is_visible {
            theme.sel_bg
        } else {
            theme.badge_bg
        };
        let tab_fg = if is_focused {
            theme.bg
        } else if is_visible {
            theme.bold
        } else {
            theme.white
        };
        spans.push(Span::styled(" ", Style::default().bg(tab_bg)));
        spans.push(Span::styled(
            status_dot,
            Style::default()
                .fg(if is_focused { theme.bg } else { dot_color })
                .bg(tab_bg),
        ));
        spans.push(Span::styled(
            format!(" {}: {}{} ", idx + 1, tab.node.name, unread_mark),
            Style::default()
                .fg(tab_fg)
                .bg(tab_bg)
                .add_modifier(if is_focused {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));
        spans.push(Span::styled(" ", Style::default().bg(theme.surface)));
    }

    if sessions.split_mode != SplitMode::Single && sessions.tabs.len() >= 2 {
        spans.push(Span::styled(
            format!(" [{}] ", sessions.split_mode.label()),
            Style::default().fg(theme.cyan).bg(theme.surface),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.surface)),
        area,
    );
}

fn render_terminal_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    tab: &crate::tui::session::SessionTab,
    focused: bool,
    pane_tag: &str,
    theme: &ThemePalette,
) {
    let border_color = if focused { theme.accent } else { theme.border };
    let status_note = match &tab.status {
        TabStatus::Connecting => {
            let secs = tab
                .connecting_since
                .map(|t| t.elapsed().as_secs())
                .unwrap_or(0);
            format!("连接中 {secs}s · ESC/Ctrl+W 取消")
        }
        TabStatus::Active => {
            if tab.auto_reconnect {
                "在线 · 自动重连:开".to_string()
            } else {
                "在线".to_string()
            }
        }
        TabStatus::Exited(code) => {
            if let Some(next_at) = tab.next_reconnect_at {
                let rem = next_at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs();
                format!(
                    "已退出({code}) · 自动重连 #{} ({}s) · Enter/r 立即重连",
                    tab.reconnect_attempts + 1,
                    rem
                )
            } else {
                format!("已退出({code}) · Enter/r 重连 · Ctrl+W关闭")
            }
        }
        TabStatus::Error(err) => {
            if let Some(next_at) = tab.next_reconnect_at {
                let rem = next_at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs();
                format!(
                    "错误: {err} · 自动重连 #{} ({}s) · Enter/r 重连",
                    tab.reconnect_attempts + 1,
                    rem
                )
            } else {
                format!("错误: {err} · Enter/r 重连")
            }
        }
    };
    let scroll_note = if tab.screen.view_offset() > 0 {
        format!(" · [回滚 +{} 行]", tab.screen.view_offset())
    } else {
        String::new()
    };
    let copy_note = if let Some(cm) = &tab.screen.copy_mode {
        let match_info = if !cm.matches.is_empty() {
            format!(
                " ({}/{})",
                cm.active_match.map_or(1, |i| i + 1),
                cm.matches.len()
            )
        } else if !cm.search_query.is_empty() {
            " (无匹配)".to_string()
        } else {
            String::new()
        };
        if cm.search_typing {
            format!(" · [搜索: {}▎{match_info}]", cm.search_query)
        } else if cm.anchor.is_some() {
            format!(" · [选区中{match_info} · y复制 Esc取消]")
        } else {
            format!(" · [复制模式{match_info} · Space选区 y复制 /搜索 Esc退出]")
        }
    } else {
        String::new()
    };
    let title_str = if tab.screen.title.is_empty() {
        format!(
            " [{pane_tag}] {} ({}@{}:{}) · {}{}{} ",
            tab.node.name,
            tab.node.user,
            tab.node.host,
            tab.node.port,
            status_note,
            scroll_note,
            copy_note
        )
    } else {
        format!(
            " [{pane_tag}] {} — {} · {}{}{} ",
            tab.node.name, tab.screen.title, status_note, scroll_note, copy_note
        )
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color).bg(theme.bg))
        .style(Style::default().bg(theme.bg))
        .title(Span::styled(
            title_str,
            Style::default()
                .fg(if focused { theme.accent } else { theme.muted })
                .add_modifier(if focused {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if matches!(tab.status, TabStatus::Connecting) {
        let spin = tab
            .connecting_since
            .map(spinner_for)
            .unwrap_or(SPINNER_FRAMES[0]);
        let secs = tab
            .connecting_since
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        let msg = vec![
            Line::from(""),
            Line::from(Span::styled(
                format!(
                    "{spin}  正在连接 {} ({}:{})",
                    tab.node.name, tab.node.host, tab.node.port
                ),
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                format!("正在建立 SSH 会话与认证 ({secs}s)…  按 ESC 或 Ctrl+W 取消"),
                Style::default().fg(theme.muted),
            )),
        ];
        frame.render_widget(
            Paragraph::new(msg)
                .alignment(ratatui::layout::Alignment::Center)
                .style(Style::default().bg(theme.bg)),
            inner,
        );
    } else {
        render_term_screen(
            frame,
            inner,
            &tab.screen,
            focused,
            theme.white,
            theme.bg,
            theme.accent,
        );
    }
}

fn render_inspector(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let sidebar_hint = if ctx.sidebar_visible {
        " \\ 隐藏侧边栏 "
    } else {
        " \\ 显示侧边栏 "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border).bg(theme.surface))
        .style(Style::default().bg(theme.surface))
        .title(Span::styled(
            " 会话详情与拓扑 ",
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Line::from(vec![Span::styled(
            sidebar_hint,
            Style::default().fg(theme.muted),
        )]));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    match ctx.tree_rows.get(ctx.selected_idx) {
        Some(TreeRow::GroupHeader {
            group,
            total,
            up_count,
            collapsed,
        }) => {
            let grp_color = group_badge_color(group, theme);
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(" 分组名称: ", Style::default().fg(theme.muted)),
                    Span::styled(
                        group.clone(),
                        Style::default().fg(grp_color).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(" 节点统计: ", Style::default().fg(theme.muted)),
                    Span::styled(
                        format!("{total} 个节点  "),
                        Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("● {up_count} 在线  "),
                        Style::default().fg(theme.green),
                    ),
                    Span::styled(
                        format!("● {} 离线/待测", total.saturating_sub(*up_count)),
                        Style::default().fg(theme.muted),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(" 展开状态: ", Style::default().fg(theme.muted)),
                    Span::styled(
                        if *collapsed { "已折叠" } else { "已展开" },
                        Style::default().fg(theme.yellow),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    " 组内节点一览",
                    Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
                )),
            ];

            for (idx, v) in ctx
                .visible
                .iter()
                .filter(|v| &v.node.group == group)
                .enumerate()
            {
                let status = ctx
                    .statuses
                    .get(&v.original_id)
                    .copied()
                    .unwrap_or(ProbeStatus::Checking);
                let (dot, dot_color) = status_symbol_and_color(status, theme);
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {:2}. ", idx + 1),
                        Style::default().fg(theme.muted),
                    ),
                    Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
                    Span::styled(
                        pad_to_display_width(&v.node.name, 20),
                        Style::default()
                            .fg(theme.white)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" {}@{}:{}", v.node.user, v.node.host, v.node.port),
                        Style::default().fg(theme.green),
                    ),
                ]));
            }

            lines.push(Line::from(""));
            let mut hints = keycap_spans("Enter/Space", "折叠/展开", theme);
            hints.extend(keycap_spans("→", "进入组内", theme));
            hints.extend(keycap_spans("a", "新增节点", theme));
            lines.push(Line::from(hints));

            frame.render_widget(
                Paragraph::new(lines)
                    .style(Style::default().bg(theme.surface))
                    .wrap(Wrap { trim: false }),
                inner,
            );
        }
        Some(TreeRow::Node { visible: v, .. }) => {
            let n = &v.node;
            let status = ctx
                .statuses
                .get(&v.original_id)
                .copied()
                .unwrap_or(ProbeStatus::Checking);
            let (status_dot, status_color) = status_symbol_and_color(status, theme);
            let latency_ms = ctx.latencies.and_then(|m| m.get(&v.original_id)).copied();
            let status_text = format_probe_status_text(status, latency_ms);
            let probe_target = resolve_probe_target(ctx.cfg, n);
            let probe_desc = if probe_target.enabled {
                format!(
                    "{status_dot} {status_text}  ({}:{})",
                    probe_target.key.0, probe_target.key.1
                )
            } else {
                format!("{status_dot} {status_text}")
            };

            let mut lines = vec![
                kv_line(
                    "节点",
                    &format!("{}  (#{})", n.name, v.original_id),
                    theme.bold,
                    theme,
                ),
                kv_line("分组", &n.group, group_badge_color(&n.group, theme), theme),
                kv_line(
                    "连接地址",
                    &format!("{}@{}:{}", n.user, n.host, n.port),
                    theme.green,
                    theme,
                ),
                kv_line("探活状态", &probe_desc, status_color, theme),
                kv_line(
                    "认证方式",
                    match n.auth_type {
                        crate::config::model::AuthType::Key => "SSH 私钥 (key)",
                        crate::config::model::AuthType::Pass => "密码 / 交互 (pass)",
                    },
                    theme.magenta,
                    theme,
                ),
                kv_line(
                    "私钥路径",
                    if n.keypath.is_empty() {
                        "-"
                    } else {
                        &n.keypath
                    },
                    theme.white,
                    theme,
                ),
                kv_line(
                    "标签",
                    if n.tags.is_empty() { "-" } else { &n.tags },
                    theme.cyan,
                    theme,
                ),
                Line::from(""),
                Line::from(Span::styled(
                    "连接链路拓扑",
                    Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
                )),
            ];

            match resolve_jump_chain(ctx.cfg, n) {
                Ok(hops) if hops.is_empty() => {
                    lines.push(Line::from(vec![
                        Span::styled("  本机 ", Style::default().fg(theme.muted)),
                        Span::styled("───▶ ", Style::default().fg(theme.accent)),
                        Span::styled(
                            format!("{} ({}:{})", n.name, n.host, n.port),
                            Style::default()
                                .fg(theme.green)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled("  [直连]", Style::default().fg(theme.muted)),
                    ]));
                }
                Ok(hops) => {
                    let mut chain_spans =
                        vec![Span::styled("  本机", Style::default().fg(theme.muted))];
                    for hop in &hops {
                        chain_spans.push(Span::styled(" ──▶ ", Style::default().fg(theme.yellow)));
                        let label = hop
                            .node_name
                            .as_deref()
                            .map(|name| format!("{name}({}:{})", hop.host, hop.port))
                            .unwrap_or_else(|| format!("{}@{}:{}", hop.user, hop.host, hop.port));
                        chain_spans.push(Span::styled(
                            label,
                            Style::default()
                                .fg(theme.yellow)
                                .add_modifier(Modifier::BOLD),
                        ));
                    }
                    chain_spans.push(Span::styled(" ──▶ ", Style::default().fg(theme.accent)));
                    chain_spans.push(Span::styled(
                        format!("{} ({}:{})", n.name, n.host, n.port),
                        Style::default()
                            .fg(theme.green)
                            .add_modifier(Modifier::BOLD),
                    ));
                    lines.push(Line::from(chain_spans));
                }
                Err(err) => {
                    lines.push(Line::from(Span::styled(
                        format!("  ⚠ 跳板配置异常: {err}"),
                        Style::default().fg(theme.red),
                    )));
                }
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "最近连接记录",
                Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
            )));
            let node_history: Vec<&HistoryEntry> = ctx
                .history
                .iter()
                .filter(|h| h.name == n.name || h.host == n.host)
                .take(4)
                .collect();
            if node_history.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  暂无该节点的历史连接记录",
                    Style::default().fg(theme.muted),
                )));
            } else {
                for h in node_history {
                    lines.push(Line::from(vec![
                        Span::styled("  • ", Style::default().fg(theme.accent)),
                        Span::styled(
                            pad_to_display_width(&h.name, 18),
                            Style::default().fg(theme.white),
                        ),
                        Span::styled(format!(" {}  ", h.host), Style::default().fg(theme.green)),
                        Span::styled(
                            format_relative_time(h.ts, ctx.now_ts),
                            Style::default().fg(theme.muted),
                        ),
                    ]));
                }
            }

            lines.push(Line::from(""));
            let mut action_hints = keycap_spans("Enter", "SSH 连接", theme);
            action_hints.extend(keycap_spans("Alt+F", "SFTP", theme));
            action_hints.extend(keycap_spans("Ctrl+P", "命令面板", theme));
            action_hints.extend(keycap_spans("e", "编辑", theme));
            action_hints.extend(keycap_spans("c", "克隆", theme));
            action_hints.extend(keycap_spans("d", "删除", theme));
            lines.push(Line::from(action_hints));

            frame.render_widget(
                Paragraph::new(lines)
                    .style(Style::default().bg(theme.surface))
                    .wrap(Wrap { trim: false }),
                inner,
            );
        }
        None => {
            let lines = vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  暂无可预览节点 — 按 'a' 新增节点，或按 ESC 重置过滤条件",
                    Style::default().fg(theme.yellow),
                )),
            ];
            frame.render_widget(
                Paragraph::new(lines).style(Style::default().bg(theme.surface)),
                inner,
            );
        }
    }
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, ctx: &RenderContext<'_>, theme: &ThemePalette) {
    if let Some(sessions) = ctx.sessions {
        if sessions.focus == WorkspaceFocus::ComposeBar {
            let active_cnt = sessions
                .tabs
                .iter()
                .filter(|t| t.status == TabStatus::Active)
                .count();
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.accent).bg(theme.surface))
                .style(Style::default().bg(theme.surface))
                .title(Span::styled(
                    format!(" 命令广播栏 (将发送到 {active_cnt} 个活跃会话) "),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
            let mut spans = vec![Span::styled(
                " ❯ ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )];
            spans.extend(text_with_cursor_spans(
                sessions.compose_input.as_str(),
                sessions.compose_input.clamped_cursor(),
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                theme.accent,
                theme.bg,
            ));
            spans.push(Span::styled("  │ ", Style::default().fg(theme.border)));
            spans.extend(keycap_spans("Enter", "广播", theme));
            spans.extend(keycap_spans("ESC", "退出广播", theme));
            frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
            return;
        }
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border).bg(theme.surface))
        .style(Style::default().bg(theme.surface));
    let inner = block.inner(area);

    let is_terminal_focus = ctx
        .sessions
        .is_some_and(|s| s.focus == WorkspaceFocus::Terminal && s.is_showing_terminal());

    let (selected_dot, dot_color, selected_info) = if is_terminal_focus {
        if let Some(tab) = ctx.sessions.and_then(|s| s.focused_tab()) {
            let (dot, color) = match &tab.status {
                TabStatus::Connecting => (
                    tab.connecting_since
                        .map(spinner_for)
                        .unwrap_or(SPINNER_FRAMES[0]),
                    theme.yellow,
                ),
                TabStatus::Active => ("●", theme.green),
                TabStatus::Exited(_) | TabStatus::Error(_) => ("●", theme.red),
            };
            (
                dot,
                color,
                format!(
                    "[终端焦点] {} ({}:{})",
                    tab.node.name, tab.node.host, tab.node.port
                ),
            )
        } else {
            ("○", theme.muted, "无活跃终端".to_string())
        }
    } else {
        match ctx.tree_rows.get(ctx.selected_idx) {
            Some(TreeRow::GroupHeader {
                group,
                total,
                up_count,
                collapsed,
            }) => {
                let icon = if *collapsed { "▸" } else { "▾" };
                (
                    icon,
                    group_badge_color(group, theme),
                    format!("分组 {group} ({up_count}/{total} 在线)"),
                )
            }
            Some(TreeRow::Node { visible: v, .. }) => {
                let status = ctx
                    .statuses
                    .get(&v.original_id)
                    .copied()
                    .unwrap_or(ProbeStatus::Checking);
                let (dot, color) = status_symbol_and_color(status, theme);
                let jump = v
                    .node
                    .jump
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|j| format!(" ↦ {j}"))
                    .unwrap_or_default();
                (
                    dot,
                    color,
                    format!(
                        "[{}] {} ({}:{}){jump}",
                        v.node.group, v.node.name, v.node.host, v.node.port
                    ),
                )
            }
            None => ("○", theme.muted, "无选中节点".to_string()),
        }
    };

    let mut spans = vec![
        Span::styled(format!(" {selected_dot} "), Style::default().fg(dot_color)),
        Span::styled(
            selected_info,
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" │ ", Style::default().fg(theme.border)),
    ];

    let used_width: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let avail = (inner.width as usize).saturating_sub(used_width);

    if let Some(msg) = ctx.status_message {
        let clipped = truncate_display_width(msg, avail.saturating_sub(4));
        let (icon, fg) = match ctx.status_level {
            Some(ToastLevel::Success) => ("✓", theme.green),
            Some(ToastLevel::Info) => ("ℹ", theme.cyan),
            Some(ToastLevel::Error) => ("✗", theme.red),
            Some(ToastLevel::Warn) | None => ("★", theme.yellow),
        };
        spans.push(Span::styled(
            format!(" {icon} {clipped} "),
            Style::default()
                .fg(fg)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ));
    } else if ctx.searching {
        let hints = [
            ("Enter", "锁定筛选"),
            ("↑↓", "选择"),
            ("←→/Ctrl+U", "编辑"),
            ("ESC", "清除退出"),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    } else if is_terminal_focus {
        let hints = [
            ("F2/Ctrl+B", "侧栏"),
            ("Alt+F/F11", "SFTP"),
            ("Alt+K", "命令面板"),
            ("Alt+-/=", "栏宽"),
            ("Alt+1-9", "切Tab"),
            ("F3/Alt+X", "分屏"),
            ("F7/Alt+/", "搜索"),
            ("F8/Alt+V", "复制"),
            ("F9/Alt+S", "片段"),
            ("F6", "广播"),
            ("Alt+M", "鼠标"),
            ("Ctrl+W", "关Tab"),
            ("Alt+0", "详情"),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    } else {
        let hints = [
            ("Enter", "连接"),
            ("Alt+F", "SFTP"),
            ("Ctrl+P", "命令"),
            ("< >", "栏宽"),
            ("/", "搜索"),
            ("Tab/[]", "分组"),
            ("a/e/c/d", "增改克隆删"),
            ("o", "原生PTY"),
            ("s", "排序"),
            ("r", "历史"),
            ("t", "主题"),
            ("F5", "探活"),
            ("h", "帮助"),
            ("q", "退出"),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

fn append_fitted_keycap_hints<'a>(
    spans: &mut Vec<Span<'a>>,
    hints: &[(&str, &str)],
    avail: usize,
    theme: &ThemePalette,
) {
    let mut cur_w = 0usize;
    for (idx, (key, label)) in hints.iter().enumerate() {
        let item_w = UnicodeWidthStr::width(*key) + 2 + UnicodeWidthStr::width(*label) + 2;
        if idx > 0 && cur_w + item_w > avail {
            if cur_w + 2 <= avail {
                spans.push(Span::styled("…", Style::default().fg(theme.muted)));
            }
            break;
        }
        spans.extend(keycap_spans(key, label, theme));
        cur_w += item_w;
    }
}

fn kv_line<'a>(label: &str, value: &str, value_color: Color, theme: &ThemePalette) -> Line<'a> {
    Line::from(vec![
        Span::styled(
            pad_to_display_width(label, 10),
            Style::default().fg(theme.muted),
        ),
        Span::styled(
            value.to_string(),
            Style::default()
                .fg(value_color)
                .add_modifier(Modifier::BOLD),
        ),
    ])
}

fn render_preview_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(68, 65, 54, 84, 16, 22, area);
    frame.render_widget(Clear, popup);

    let Some(v) = visible_node_at_row(ctx.tree_rows, ctx.selected_idx) else {
        return;
    };
    let n = &v.node;
    let status = ctx
        .statuses
        .get(&v.original_id)
        .copied()
        .unwrap_or(ProbeStatus::Checking);
    let (status_dot, status_color) = status_symbol_and_color(status, theme);
    let latency_ms = ctx.latencies.and_then(|m| m.get(&v.original_id)).copied();
    let status_text = format_probe_status_text(status, latency_ms);

    let mut preview_hints = keycap_spans("Enter", "连接", theme);
    preview_hints.extend(keycap_spans("e", "编辑", theme));
    preview_hints.extend(keycap_spans("c", "克隆", theme));
    preview_hints.extend(keycap_spans("ESC", "关闭", theme));

    let lines = vec![
        kv_line("ID", &format!("#{}", v.original_id), theme.accent, theme),
        kv_line("名称", &n.name, theme.bold, theme),
        kv_line("分组", &n.group, theme.blue, theme),
        kv_line(
            "地址",
            &format!("{}@{}:{}", n.user, n.host, n.port),
            theme.green,
            theme,
        ),
        kv_line(
            "状态",
            &format!("{status_dot} {status_text}"),
            status_color,
            theme,
        ),
        kv_line("认证方式", n.auth_type.as_str(), theme.magenta, theme),
        kv_line(
            "私钥路径",
            if n.keypath.is_empty() {
                "-"
            } else {
                &n.keypath
            },
            theme.white,
            theme,
        ),
        kv_line(
            "跳板机",
            n.jump.as_deref().filter(|s| !s.is_empty()).unwrap_or("-"),
            theme.yellow,
            theme,
        ),
        kv_line(
            "探活策略",
            n.probe.map(|p| p.as_str()).unwrap_or("auto(tcp)"),
            theme.cyan,
            theme,
        ),
        kv_line(
            "标签",
            if n.tags.is_empty() { "-" } else { &n.tags },
            theme.cyan,
            theme,
        ),
        Line::from(""),
        Line::from(preview_hints),
    ];

    let block = modal_block("节点详情预览", theme);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn help_row<'a>(k1: &str, d1: &str, k2: &str, d2: &str, theme: &ThemePalette) -> Line<'a> {
    let mut spans = vec![
        Span::styled(
            format!(" {} ", pad_to_display_width(k1, 15)),
            Style::default()
                .fg(theme.bold)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", pad_to_display_width(d1, 16)),
            Style::default().fg(theme.white),
        ),
    ];
    if !k2.is_empty() {
        spans.push(Span::styled(
            format!(" {} ", pad_to_display_width(k2, 10)),
            Style::default()
                .fg(theme.bold)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {d2}"),
            Style::default().fg(theme.white),
        ));
    }
    Line::from(spans)
}

fn render_help_modal(frame: &mut Frame<'_>, area: Rect, theme: &ThemePalette) {
    let popup = centered_rect_bounded(78, 80, 68, 96, 22, 28, area);
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(Span::styled(
            format!("SSH Manager v{VERSION} 快捷键指南"),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "导航与过滤",
            Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
        )),
        help_row(
            "↑↓ / jk / PgUp",
            "选择节点",
            "g G / Home End",
            "跳到首/尾",
            theme,
        ),
        help_row(
            "Enter / Shift+↵",
            "智能连接/新开Tab",
            "/ / Ctrl+F",
            "搜索 (#tag/@分组)",
            theme,
        ),
        help_row(
            "Tab / [ ]",
            "切换分组过滤",
            "←→ / Space",
            "折叠/展开分组",
            theme,
        ),
        help_row(
            "\\ / F2 / Ctrl+B",
            "侧边栏 ↔ 终端焦点",
            "Alt+1-9 / ←→",
            "切换会话标签页",
            theme,
        ),
        help_row(
            "F3 / Alt+P / X",
            "分屏 / 切/换窗格",
            "< > 0 / Alt+- =",
            "栏宽调节(支持拖拽)",
            theme,
        ),
        help_row(
            "F6 / Ctrl+W / M",
            "广播 / 关Tab / 鼠标",
            "Alt+0 / F4 / ShPg",
            "详情 / 原生 / 回滚",
            theme,
        ),
        help_row(
            "F7 / Alt+/",
            "终端搜索 (n/N)",
            "F8 / Alt+V",
            "选区复制 (鼠标拖选)",
            theme,
        ),
        help_row(
            "F9 / Alt+S",
            "命令片段 (/ a d)",
            "F10 / F11 Alt+F",
            "导出日志 / SFTP双栏",
            theme,
        ),
        help_row(
            "ESC / Ctrl+C",
            "退出删除/清过滤",
            "Alt+K",
            "任意焦点开命令面板",
            theme,
        ),
        Line::from(""),
        Line::from(Span::styled(
            "节点管理与视图",
            Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
        )),
        help_row(
            "a / e / c",
            "添加 / 编辑 / 克隆",
            "d / u",
            "删除 / 撤销",
            theme,
        ),
        help_row(
            "p / s / F5",
            "预览 / 排序 / 探活",
            "r / t",
            "历史重连 / 主题",
            theme,
        ),
        help_row("x / i", "导出 / 导入配置", "h / q", "帮助 / 退出", theme),
        Line::from(""),
        Line::from(Span::styled(
            "表单提示: 直接键入即编辑 · ←→ 选组/跳板/密钥 · Ctrl+T 显隐密码 · Ctrl+S 保存",
            Style::default().fg(theme.yellow),
        )),
        Line::from(""),
        Line::from(keycap_spans("任意键", "返回列表", theme)),
    ];

    let block = modal_block("帮助", theme);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn render_history_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(68, 66, 52, 84, 14, 24, area);
    frame.render_widget(Clear, popup);

    let block = modal_block("最近连接（Enter 直连）", theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(2)])
        .split(inner);

    if ctx.history.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "暂无连接历史",
                Style::default().fg(theme.yellow),
            )))
            .style(Style::default().bg(theme.surface)),
            chunks[0],
        );
    } else {
        let cursor = ctx.history_cursor.min(ctx.history.len() - 1);
        let max_rows = chunks[0].height as usize;
        let start = cursor.saturating_sub(max_rows.saturating_sub(1));
        let end = (start + max_rows).min(ctx.history.len());
        let name_w = (chunks[0].width as usize / 3).clamp(14, 24);
        let host_w = (chunks[0].width as usize / 3).clamp(16, 28);

        let items: Vec<ListItem<'_>> = ctx.history[start..end]
            .iter()
            .enumerate()
            .map(|(rel_idx, h)| {
                let abs_idx = start + rel_idx;
                let selected = abs_idx == cursor;
                let row_bg = if selected {
                    theme.sel_bg
                } else {
                    theme.surface
                };
                let marker = if selected { "▎" } else { " " };
                let rel_time = format_relative_time(h.ts, ctx.now_ts);
                let name_style = if selected {
                    Style::default()
                        .fg(theme.bold)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.white).bg(row_bg)
                };
                let spans = vec![
                    Span::styled(
                        format!("{marker} "),
                        Style::default()
                            .fg(theme.accent)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:2}. ", abs_idx + 1),
                        Style::default().fg(theme.muted).bg(row_bg),
                    ),
                    Span::styled(
                        format!("{} ", pad_to_display_width(&h.name, name_w)),
                        name_style,
                    ),
                    Span::styled(
                        format!("{} ", pad_to_display_width(&h.host, host_w)),
                        Style::default().fg(theme.green).bg(row_bg),
                    ),
                    Span::styled(rel_time, Style::default().fg(theme.muted).bg(row_bg)),
                ];
                ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg))
            })
            .collect();

        frame.render_widget(
            List::new(items).style(Style::default().bg(theme.surface)),
            chunks[0],
        );
    }

    let mut hint_spans = Vec::new();
    if !ctx.history.is_empty() {
        hint_spans.extend(keycap_spans("↑↓", "选择", theme));
        hint_spans.extend(keycap_spans("Enter", "直连", theme));
    }
    hint_spans.extend(keycap_spans("ESC", "关闭", theme));
    frame.render_widget(
        Paragraph::new(vec![Line::from(""), Line::from(hint_spans)])
            .style(Style::default().bg(theme.surface)),
        chunks[1],
    );
}

fn render_theme_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(58, 72, 48, 66, 18, 22, area);
    frame.render_widget(Clear, popup);

    let block = modal_block("选择主题", theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut items = Vec::with_capacity(THEME_NAMES.len());
    for (idx, name) in THEME_NAMES.iter().enumerate() {
        let palette = ThemePalette::by_name(name).unwrap_or_default();
        let selected = idx == ctx.theme_cursor;
        let is_saved = *name == ctx.theme.name;
        let row_bg = if selected {
            theme.sel_bg
        } else {
            theme.surface
        };
        let marker = if selected { "▎" } else { " " };
        let active_dot = if is_saved { "●" } else { " " };

        let name_style = if selected {
            Style::default()
                .fg(theme.bold)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.white).bg(row_bg)
        };

        let spans = vec![
            Span::styled(
                format!("{marker} "),
                Style::default()
                    .fg(theme.accent)
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{active_dot} "),
                Style::default().fg(theme.green).bg(row_bg),
            ),
            Span::styled(
                format!("{} ", pad_to_display_width(palette.name, 12)),
                name_style,
            ),
            Span::styled(
                format!("{} ", pad_to_display_width(palette.label, 11)),
                Style::default().fg(theme.muted).bg(row_bg),
            ),
            Span::styled("██", Style::default().fg(palette.red).bg(row_bg)),
            Span::styled(" ", Style::default().bg(row_bg)),
            Span::styled("██", Style::default().fg(palette.green).bg(row_bg)),
            Span::styled(" ", Style::default().bg(row_bg)),
            Span::styled("██", Style::default().fg(palette.yellow).bg(row_bg)),
            Span::styled(" ", Style::default().bg(row_bg)),
            Span::styled("██", Style::default().fg(palette.blue).bg(row_bg)),
            Span::styled(" ", Style::default().bg(row_bg)),
            Span::styled("██", Style::default().fg(palette.accent).bg(row_bg)),
        ];
        items.push(ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg)));
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(THEME_NAMES.len() as u16),
            Constraint::Length(2),
        ])
        .split(inner);

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.surface)),
        chunks[0],
    );

    let mut hint_spans = Vec::new();
    hint_spans.extend(keycap_spans("↑↓", "实时预览", theme));
    hint_spans.extend(keycap_spans("Enter", "保存", theme));
    hint_spans.extend(keycap_spans("ESC", "取消", theme));
    frame.render_widget(
        Paragraph::new(vec![Line::from(""), Line::from(hint_spans)])
            .style(Style::default().bg(theme.surface)),
        chunks[1],
    );
}

fn render_form_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(72, 76, 56, 86, 18, 22, area);
    frame.render_widget(Clear, popup);

    let Some(form) = ctx.form else {
        return;
    };

    let title = if form.edit_id.is_some() {
        "编辑节点"
    } else {
        "添加新节点"
    };

    let block = modal_block(title, theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut items = Vec::with_capacity(FormField::ALL.len());
    for (idx, field) in FormField::ALL.iter().enumerate() {
        let is_focus = idx == form.focused;
        let row_bg = if is_focus {
            theme.sel_bg
        } else {
            theme.surface
        };
        let raw_val = &form.values[idx];
        let is_empty = raw_val.is_empty();

        let label_style = Style::default()
            .fg(if is_focus { theme.cyan } else { theme.muted })
            .bg(row_bg);
        let val_style = if is_empty && !(is_focus && form.editing) {
            Style::default().fg(theme.muted).bg(row_bg)
        } else if is_focus {
            Style::default()
                .fg(theme.bold)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.white).bg(row_bg)
        };

        let mut spans = vec![
            Span::styled(
                if is_focus { "▎ " } else { "  " },
                Style::default()
                    .fg(theme.accent)
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}: ", pad_to_display_width(field.label(), 9)),
                label_style,
            ),
        ];

        if is_focus && form.editing {
            if *field == FormField::Pass && !form.reveal_pass && !is_secret_reference(raw_val) {
                let char_count = raw_val.chars().count();
                let masked: String = "•".repeat(char_count);
                let byte_pos = raw_val.len().min(form.cursor);
                let char_cursor = raw_val[..byte_pos].chars().count();
                let masked_byte_cursor = masked
                    .char_indices()
                    .nth(char_cursor)
                    .map(|(i, _)| i)
                    .unwrap_or(masked.len());
                spans.extend(text_with_cursor_spans(
                    &masked,
                    masked_byte_cursor,
                    val_style,
                    theme.accent,
                    theme.bg,
                ));
            } else {
                spans.extend(text_with_cursor_spans(
                    raw_val,
                    form.cursor,
                    val_style,
                    theme.accent,
                    theme.bg,
                ));
            }
            if *field == FormField::Pass {
                spans.push(Span::styled(
                    "  [Ctrl+T 显隐]",
                    Style::default().fg(theme.muted).bg(row_bg),
                ));
            }
        } else {
            let shown = if *field == FormField::Pass && !is_empty {
                if form.reveal_pass || is_secret_reference(raw_val) {
                    raw_val.clone()
                } else {
                    "•".repeat(raw_val.chars().count().max(1))
                }
            } else if is_empty {
                if *field == FormField::Probe {
                    "(自动)".to_string()
                } else {
                    "(空)".to_string()
                }
            } else {
                raw_val.clone()
            };
            spans.push(Span::styled(shown, val_style));
            if is_focus {
                if field.is_choice() {
                    spans.push(Span::styled(
                        "  ◂ ←→/Space 切换",
                        Style::default().fg(theme.muted).bg(row_bg),
                    ));
                } else if matches!(
                    field,
                    FormField::Group | FormField::Jump | FormField::Keypath
                ) {
                    spans.push(Span::styled(
                        "  ◂ ←→ 候选",
                        Style::default().fg(theme.muted).bg(row_bg),
                    ));
                } else if *field == FormField::Pass {
                    spans.push(Span::styled(
                        "  [Ctrl+T 显隐]",
                        Style::default().fg(theme.muted).bg(row_bg),
                    ));
                }
            }
        }
        items.push(ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg)));
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(FormField::ALL.len() as u16),
            Constraint::Length(3),
        ])
        .split(inner);

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.surface)),
        chunks[0],
    );

    let mut bottom_lines = Vec::new();
    if let Some(err) = &form.error {
        bottom_lines.push(Line::from(Span::styled(
            format!(" ⚠ {err}"),
            Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
        )));
    } else {
        bottom_lines.push(Line::from(""));
    }
    let mut hint_spans = Vec::new();
    if form.editing {
        hint_spans.extend(keycap_spans("←→/↑↓", "光标/字段", theme));
        hint_spans.extend(keycap_spans("Ctrl+T", "显隐", theme));
        hint_spans.extend(keycap_spans("Enter", "完成", theme));
        hint_spans.extend(keycap_spans("Ctrl+S", "保存", theme));
    } else {
        hint_spans.extend(keycap_spans("↑↓/←→", "切/选", theme));
        hint_spans.extend(keycap_spans("输入", "编辑", theme));
        hint_spans.extend(keycap_spans("Ctrl+T", "显隐", theme));
        hint_spans.extend(keycap_spans("Ctrl+S", "保存", theme));
        hint_spans.extend(keycap_spans("ESC", "退", theme));
    }
    bottom_lines.push(Line::from(hint_spans));

    frame.render_widget(
        Paragraph::new(bottom_lines).style(Style::default().bg(theme.surface)),
        chunks[1],
    );
}

fn render_io_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(72, 55, 52, 86, 11, 18, area);
    frame.render_widget(Clear, popup);

    let Some(io) = ctx.io_prompt else {
        return;
    };

    let mut lines: Vec<Line<'_>> = io
        .prompt
        .lines()
        .map(|line| {
            Line::from(Span::styled(
                line.to_string(),
                Style::default()
                    .fg(theme.yellow)
                    .add_modifier(Modifier::BOLD),
            ))
        })
        .collect();
    lines.push(Line::from(""));
    if let Some(out) = &io.output_preview {
        lines.push(Line::from(Span::styled(
            out.as_str(),
            Style::default().fg(theme.white),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(keycap_spans("任意键", "返回", theme)));
    } else if matches!(
        io.mode,
        IoInputMode::ChooseExport | IoInputMode::ChooseImport
    ) {
        let keys_hint = if io.mode == IoInputMode::ChooseExport {
            "1-4"
        } else {
            "1-3"
        };
        let mut hints = keycap_spans(keys_hint, "选择", theme);
        hints.extend(keycap_spans("ESC", "取消", theme));
        lines.push(Line::from(hints));
    } else {
        let input_style = Style::default()
            .fg(theme.bold)
            .bg(theme.badge_bg)
            .add_modifier(Modifier::BOLD);
        let mut input_spans = vec![Span::styled(
            " ❯ ",
            Style::default().fg(theme.accent).bg(theme.badge_bg),
        )];
        input_spans.extend(text_with_cursor_spans(
            &io.input,
            io.input_cursor,
            input_style,
            theme.accent,
            theme.bg,
        ));
        input_spans.push(Span::styled(" ", Style::default().bg(theme.badge_bg)));
        lines.push(Line::from(input_spans));
        lines.push(Line::from(""));
        let mut hints = keycap_spans("Enter", "确认", theme);
        hints.extend(keycap_spans("Ctrl+U", "清空", theme));
        hints.extend(keycap_spans("ESC", "取消", theme));
        lines.push(Line::from(hints));
    }

    let block = modal_block(&io.title, theme);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}
