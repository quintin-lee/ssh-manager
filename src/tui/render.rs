use crate::config::model::ConfigFile;
use crate::error::VERSION;
use crate::history::HistoryEntry;
use crate::probe::ProbeStatus;
use crate::tui::filter::{highlight_byte_ranges, SortMode, VisibleNode};
use crate::tui::form::{FormField, NodeFormState};
use crate::tui::theme::{ThemePalette, THEME_NAMES};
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
pub enum AppView {
    List,
    Preview,
    Help,
    History,
    ThemePicker,
    Form,
    ExportMenu,
    ImportMenu,
}

#[derive(Debug, Clone)]
pub struct IoPromptState {
    pub title: String,
    pub prompt: String,
    pub input: String,
    pub output_preview: Option<String>,
    pub mode: IoInputMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoInputMode {
    ChooseExport,
    ExportFilePath,
    ShowBase64,
    ChooseImport,
    ImportBase64,
    ImportFilePath,
}

pub struct RenderContext<'a> {
    pub view: AppView,
    pub visible: &'a [VisibleNode],
    pub selected_idx: usize,
    pub scroll_offset: usize,
    pub filter_key: &'a str,
    pub delete_mode: bool,
    pub sort_mode: SortMode,
    pub theme: &'a ThemePalette,
    pub statuses: &'a HashMap<usize, ProbeStatus>,
    pub history: &'a [HistoryEntry],
    pub theme_cursor: usize,
    pub form: Option<&'a NodeFormState>,
    pub io_prompt: Option<&'a IoPromptState>,
    pub status_message: Option<&'a str>,
    pub total_nodes: usize,
    pub config_path: &'a str,
    pub cfg: &'a ConfigFile,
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

fn centered_rect_bounded(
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

fn modal_block<'a>(title: &'a str, theme: &ThemePalette) -> Block<'a> {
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

fn keycap_spans<'a>(key: &str, label: &str, theme: &ThemePalette) -> Vec<Span<'a>> {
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

fn status_symbol_and_color(status: ProbeStatus, theme: &ThemePalette) -> (&'static str, Color) {
    match status {
        ProbeStatus::Up => ("●", theme.green),
        ProbeStatus::Down => ("●", theme.red),
        ProbeStatus::Checking => ("◌", theme.yellow),
        ProbeStatus::Disabled => ("○", theme.muted),
    }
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
    render_list(frame, chunks[1], ctx, &theme);
    render_footer(frame, chunks[2], ctx, &theme);

    if ctx.view != AppView::List {
        frame
            .buffer_mut()
            .set_style(area, Style::default().add_modifier(Modifier::DIM));
    }

    match ctx.view {
        AppView::List => {}
        AppView::Preview => render_preview_modal(frame, area, ctx, &theme),
        AppView::Help => render_help_modal(frame, area, &theme),
        AppView::History => render_history_modal(frame, area, ctx, &theme),
        AppView::ThemePicker => render_theme_modal(frame, area, ctx, &theme),
        AppView::Form => render_form_modal(frame, area, ctx, &theme),
        AppView::ExportMenu | AppView::ImportMenu => render_io_modal(frame, area, ctx, &theme),
    }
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

    let filter_span = if ctx.filter_key.is_empty() {
        Span::styled(
            " ⌕ 输入关键字或 #tag 过滤 ",
            Style::default().fg(theme.muted),
        )
    } else {
        Span::styled(
            format!(" ⌕ {} ", ctx.filter_key),
            Style::default()
                .fg(theme.yellow)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        )
    };

    let title_line = Line::from(vec![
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
        filter_span,
    ]);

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

fn render_list(frame: &mut Frame<'_>, area: Rect, ctx: &RenderContext<'_>, theme: &ThemePalette) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border).bg(theme.bg))
        .style(Style::default().bg(theme.bg))
        .title(Span::styled(
            " 节点列表 ",
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Line::from(vec![Span::styled(
            format!(" 主题: {} ", theme.label),
            Style::default().fg(theme.muted),
        )]));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if ctx.visible.is_empty() {
        let msg = if ctx.total_nodes == 0 {
            "暂无节点 — 按 'a' 添加节点，或使用 --import-ssh-config 导入"
        } else {
            "无匹配节点 — 按 ESC 清除当前过滤条件"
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
    let start = ctx.scroll_offset.min(ctx.visible.len().saturating_sub(1));
    let end = (start + list_height).min(ctx.visible.len());

    let width = inner.width as usize;
    let name_w = (width / 5).clamp(14, 24);
    let group_w = (width / 7).clamp(10, 16);
    let addr_w = (width / 4).clamp(18, 28);

    let items: Vec<ListItem<'_>> = ctx.visible[start..end]
        .iter()
        .enumerate()
        .map(|(rel_idx, v)| {
            let abs_idx = start + rel_idx;
            let selected = abs_idx == ctx.selected_idx;
            let status = ctx
                .statuses
                .get(&v.original_id)
                .copied()
                .unwrap_or(ProbeStatus::Checking);

            let (dot, dot_color) = status_symbol_and_color(status, theme);

            let shortcut = if abs_idx < 9 {
                format!("{}", abs_idx + 1)
            } else {
                " ".to_string()
            };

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

            let base_fg = if selected { theme.bold } else { theme.white };
            let mut base_style = Style::default().fg(base_fg).bg(row_bg);
            if selected {
                base_style = base_style.add_modifier(Modifier::BOLD);
            }
            let hl_style = Style::default()
                .fg(theme.yellow)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);

            let name_padded = pad_to_display_width(&v.node.name, name_w);
            let group_padded = pad_to_display_width(&v.node.group, group_w);
            let addr_str = format!("{}@{}:{}", v.node.user, v.node.host, v.node.port);
            let addr_padded = pad_to_display_width(&addr_str, addr_w);

            let auth_badge = match v.node.auth_type {
                crate::config::model::AuthType::Key => " KEY ",
                crate::config::model::AuthType::Pass => " PWD ",
            };

            let mut spans = vec![
                Span::styled(
                    if selected { "▎ " } else { "  " },
                    Style::default()
                        .fg(if ctx.delete_mode {
                            theme.red
                        } else {
                            theme.accent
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
            spans.extend(highlighted_spans(
                &name_padded,
                ctx.filter_key,
                base_style,
                hl_style,
            ));
            spans.push(Span::styled(" ", base_style));
            spans.push(Span::styled(
                group_padded,
                Style::default().fg(theme.blue).bg(row_bg),
            ));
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

            ListItem::new(Line::from(spans)).style(Style::default().bg(row_bg))
        })
        .collect();

    frame.render_widget(List::new(items).style(Style::default().bg(theme.bg)), inner);

    if ctx.visible.len() > list_height {
        let mut sb_state = ScrollbarState::new(ctx.visible.len()).position(ctx.selected_idx);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .thumb_style(Style::default().fg(theme.accent))
                .track_style(Style::default().fg(theme.border)),
            inner,
            &mut sb_state,
        );
    }
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, ctx: &RenderContext<'_>, theme: &ThemePalette) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border).bg(theme.surface))
        .style(Style::default().bg(theme.surface));
    let inner = block.inner(area);

    let (selected_dot, dot_color, selected_info) = ctx
        .visible
        .get(ctx.selected_idx)
        .map(|v| {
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
                format!("{} ({}:{}){jump}", v.node.name, v.node.host, v.node.port),
            )
        })
        .unwrap_or(("○", theme.muted, "无选中节点".to_string()));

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
        spans.push(Span::styled(
            format!(" ★ {msg} "),
            Style::default()
                .fg(theme.yellow)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        let hints = [
            ("Enter/1-9", "连接"),
            ("a", "添加"),
            ("e", "编辑"),
            ("d", "删除"),
            ("p", "预览"),
            ("s", "排序"),
            ("t", "主题"),
            ("r", "历史"),
            ("x/i", "导出入"),
            ("u", "撤销"),
            ("h", "帮助"),
            ("q", "退出"),
        ];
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

    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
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

    let Some(v) = ctx.visible.get(ctx.selected_idx) else {
        return;
    };
    let n = &v.node;
    let status = ctx
        .statuses
        .get(&v.original_id)
        .copied()
        .unwrap_or(ProbeStatus::Checking);
    let (status_dot, status_color) = status_symbol_and_color(status, theme);
    let status_text = match status {
        ProbeStatus::Up => "在线 (Up)",
        ProbeStatus::Down => "不可达 (Down)",
        ProbeStatus::Checking => "探测中...",
        ProbeStatus::Disabled => "已禁用探活",
    };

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
        Line::from(keycap_spans("任意键", "关闭预览", theme)),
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
    let popup = centered_rect_bounded(74, 72, 66, 92, 19, 24, area);
    frame.render_widget(Clear, popup);

    let lines =
        vec![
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
        help_row("↑ ↓ / PgUp PgDn", "选择节点", "g / G", "跳到首/尾", theme),
        help_row("Enter / 1-9", "连接节点", "直接输入", "过滤 (#tag)", theme),
        help_row("ESC / Backspace", "清除/删减过滤", "Ctrl+C", "重置过滤", theme),
        Line::from(""),
        Line::from(Span::styled(
            "节点管理与视图",
            Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
        )),
        help_row("a / e", "添加 / 编辑节点", "d / u", "删除 / 撤销", theme),
        help_row("p / s", "详情预览 / 排序", "r / t", "历史 / 主题", theme),
        help_row("x / i", "导出 / 导入配置", "h / q", "帮助 / 退出", theme),
        Line::from(""),
        Line::from(Span::styled(
            "安全提示: 推荐使用 SSH 密钥或 (env:VAR) 引用密码，支持 jump 跳板机与异步 TCP 探活。",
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
    let popup = centered_rect_bounded(65, 62, 48, 80, 12, 22, area);
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line<'_>> = if ctx.history.is_empty() {
        vec![Line::from(Span::styled(
            "暂无连接历史",
            Style::default().fg(theme.yellow),
        ))]
    } else {
        ctx.history
            .iter()
            .enumerate()
            .map(|(i, h)| {
                Line::from(vec![
                    Span::styled(format!("{:2}. ", i + 1), Style::default().fg(theme.muted)),
                    Span::styled(
                        format!("{:<18} ", h.name),
                        Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(h.host.clone(), Style::default().fg(theme.green)),
                ])
            })
            .collect()
    };
    lines.push(Line::from(""));
    lines.push(Line::from(keycap_spans("任意键", "返回列表", theme)));

    let block = modal_block("最近连接", theme);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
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
        let shown = if *field == FormField::Pass && !form.editing && !is_empty {
            if raw_val.starts_with("(env:") || raw_val.starts_with("${") {
                raw_val.clone()
            } else {
                "••••••••".to_string()
            }
        } else if is_empty {
            "(空)".to_string()
        } else {
            raw_val.clone()
        };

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
            Span::styled(shown, val_style),
        ];
        if is_focus && form.editing {
            spans.push(Span::styled(
                "█",
                Style::default().fg(theme.accent).bg(row_bg),
            ));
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
    hint_spans.extend(keycap_spans("↑↓/Tab", "切换", theme));
    hint_spans.extend(keycap_spans("Enter", "编辑/确认", theme));
    hint_spans.extend(keycap_spans("Ctrl+S", "保存", theme));
    hint_spans.extend(keycap_spans("ESC", "取消", theme));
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

    let mut lines = vec![
        Line::from(Span::styled(
            io.prompt.clone(),
            Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    if let Some(out) = &io.output_preview {
        lines.push(Line::from(Span::styled(
            out.as_str(),
            Style::default().fg(theme.white),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(keycap_spans("任意键", "返回", theme)));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" ❯ ", Style::default().fg(theme.accent).bg(theme.badge_bg)),
            Span::styled(
                format!("{} ", io.input),
                Style::default()
                    .fg(theme.bold)
                    .bg(theme.badge_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("█", Style::default().fg(theme.accent).bg(theme.badge_bg)),
        ]));
        lines.push(Line::from(""));
        let mut hints = keycap_spans("Enter", "确认", theme);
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
