use crate::config::model::ConfigFile;
use crate::error::VERSION;
use crate::history::HistoryEntry;
use crate::probe::ProbeStatus;
use crate::tui::filter::{highlight_byte_ranges, SortMode, VisibleNode};
use crate::tui::form::{FormField, NodeFormState};
use crate::tui::theme::{ThemePalette, THEME_NAMES};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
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

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

pub fn render_app(frame: &mut Frame<'_>, ctx: &RenderContext<'_>) {
    let area = frame.area();
    let theme = if ctx.view == AppView::ThemePicker {
        ThemePalette::by_name(THEME_NAMES[ctx.theme_cursor]).unwrap_or_else(|| ctx.theme.clone())
    } else {
        ctx.theme.clone()
    };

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
            " [删除模式: Enter删除 / d退出] ",
            Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(" 排序:{} ", ctx.sort_mode.label()),
            Style::default().fg(theme.cyan),
        )
    };

    let filter_span = if ctx.filter_key.is_empty() {
        Span::styled(
            "直接输入过滤 (支持 #tag)",
            Style::default().fg(theme.white).add_modifier(Modifier::DIM),
        )
    } else {
        Span::styled(
            format!("过滤: {}", ctx.filter_key),
            Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD),
        )
    };

    let title_line = Line::from(vec![
        Span::styled(
            format!(" SSH Manager v{VERSION} "),
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("({}/{}) ", ctx.visible.len(), ctx.total_nodes),
            Style::default().fg(theme.accent),
        ),
        Span::styled(
            format!("在线:{up_count} "),
            Style::default().fg(theme.green),
        ),
        mode_tag,
        Span::raw("│ "),
        filter_span,
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if ctx.delete_mode {
            theme.red
        } else {
            theme.accent
        }))
        .title(Span::styled(
            format!(" {} ", ctx.config_path),
            Style::default().fg(theme.white).add_modifier(Modifier::DIM),
        ));
    frame.render_widget(Paragraph::new(title_line).block(block), area);
}

fn render_list(frame: &mut Frame<'_>, area: Rect, ctx: &RenderContext<'_>, theme: &ThemePalette) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            " 节点列表 ",
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if ctx.visible.is_empty() {
        let msg = if ctx.total_nodes == 0 {
            "暂无节点，按 'a' 添加节点或使用 --import-ssh-config 导入"
        } else {
            "无匹配节点，按 ESC 清除过滤条件"
        };
        let p = Paragraph::new(Line::from(Span::styled(
            msg,
            Style::default().fg(theme.yellow),
        )));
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

            let (dot, dot_color) = match status {
                ProbeStatus::Up => ("●", theme.green),
                ProbeStatus::Down => ("●", theme.red),
                ProbeStatus::Checking => ("◌", theme.yellow),
                ProbeStatus::Disabled => ("○", theme.white),
            };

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
                ratatui::style::Color::Reset
            };

            let base_fg = if selected { theme.bold } else { theme.white };
            let base_style = Style::default().fg(base_fg).bg(row_bg);
            let hl_style = Style::default()
                .fg(theme.yellow)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);

            let name_padded = pad_to_display_width(&v.node.name, name_w);
            let group_padded = pad_to_display_width(&v.node.group, group_w);
            let addr_str = format!("{}@{}:{}", v.node.user, v.node.host, v.node.port);
            let addr_padded = pad_to_display_width(&addr_str, addr_w);

            let auth_badge = match v.node.auth_type {
                crate::config::model::AuthType::Key => "[K]",
                crate::config::model::AuthType::Pass => "[P]",
            };

            let mut spans = vec![
                Span::styled(
                    if selected { "▸ " } else { "  " },
                    Style::default().fg(theme.accent).bg(row_bg),
                ),
                Span::styled(
                    format!("{shortcut} "),
                    Style::default().fg(theme.cyan).bg(row_bg),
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
            spans.push(Span::styled(
                format!(" {auth_badge}"),
                Style::default().fg(theme.magenta).bg(row_bg),
            ));

            if let Some(jump) = v.node.jump.as_deref().filter(|s| !s.is_empty()) {
                spans.push(Span::styled(
                    format!(" ↦ {jump}"),
                    Style::default().fg(theme.yellow).bg(row_bg),
                ));
            }
            if !v.node.tags.trim().is_empty() {
                spans.push(Span::styled(
                    format!(" #{}", v.node.tags.replace(',', " #")),
                    Style::default().fg(theme.cyan).bg(row_bg),
                ));
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    frame.render_widget(List::new(items), inner);

    if ctx.visible.len() > list_height {
        let mut sb_state = ScrollbarState::new(ctx.visible.len()).position(ctx.selected_idx);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            inner,
            &mut sb_state,
        );
    }
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, ctx: &RenderContext<'_>, theme: &ThemePalette) {
    let selected_info = ctx
        .visible
        .get(ctx.selected_idx)
        .map(|v| {
            let jump = v
                .node
                .jump
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|j| format!(" (via {j})"))
                .unwrap_or_default();
            format!(
                "选中: {}@{}:{}{jump}",
                v.node.name, v.node.host, v.node.port
            )
        })
        .unwrap_or_else(|| "无选中节点".to_string());

    let msg_or_keys = ctx
        .status_message
        .unwrap_or("Enter/1-9:连接 a:添加 e:编辑 d:删除 u:撤销 p:预览 s:排序 r:历史 t:主题 x/i:导出入 h:帮助 q:退出");

    let line = Line::from(vec![
        Span::styled(
            format!(" {selected_info} "),
            Style::default().fg(theme.green),
        ),
        Span::raw("│ "),
        Span::styled(msg_or_keys, Style::default().fg(theme.cyan)),
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent));
    frame.render_widget(Paragraph::new(line).block(block), area);
}

fn render_preview_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect(68, 65, area);
    frame.render_widget(Clear, popup);

    let Some(v) = ctx.visible.get(ctx.selected_idx) else {
        return;
    };
    let n = &v.node;
    let lines = vec![
        Line::from(format!(" ID      : {}", v.original_id)),
        Line::from(format!(" 名称    : {}", n.name)),
        Line::from(format!(" 分组    : {}", n.group)),
        Line::from(format!(" 地址    : {}:{}", n.host, n.port)),
        Line::from(format!(" 用户    : {}", n.user)),
        Line::from(format!(" 认证    : {}", n.auth_type.as_str())),
        Line::from(format!(
            " 私钥    : {}",
            if n.keypath.is_empty() {
                "-"
            } else {
                &n.keypath
            }
        )),
        Line::from(format!(" 跳板机  : {}", n.jump.as_deref().unwrap_or("-"))),
        Line::from(format!(
            " 探活    : {}",
            n.probe.map(|p| p.as_str()).unwrap_or("auto(tcp)")
        )),
        Line::from(format!(
            " 标签    : {}",
            if n.tags.is_empty() { "-" } else { &n.tags }
        )),
        Line::from(""),
        Line::from(Span::styled(
            " 按任意键关闭预览...",
            Style::default().fg(theme.yellow),
        )),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            " 节点详情预览 ",
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        ));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn render_help_modal(frame: &mut Frame<'_>, area: Rect, theme: &ThemePalette) {
    let popup = centered_rect(72, 72, area);
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(Span::styled(
            format!(" SSH Manager v{VERSION} 帮助"),
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(" ↑ ↓ / PgUp PgDn : 选择节点        g / G      : 跳到顶部 / 底部"),
        Line::from(" Enter / 1-9     : 连接节点        输入文字   : 实时过滤 (支持 #tag)"),
        Line::from(" ESC / Backspace : 清除/删减过滤   Ctrl+C     : 重置过滤并返回顶部"),
        Line::from(""),
        Line::from(" a 添加   e 编辑   d 删除模式   u 撤销删除   p 预览   s 排序"),
        Line::from(" r 历史   x 导出   i 导入       t 主题       h 帮助   q 退出"),
        Line::from(""),
        Line::from(Span::styled(
            " 安全提示: 推荐使用 SSH 密钥或 (env:VAR) 引用密码，支持 jump 跳板机与异步 TCP 探活。",
            Style::default().fg(theme.yellow),
        )),
        Line::from(""),
        Line::from(Span::styled(
            " 按任意键返回...",
            Style::default().fg(theme.cyan),
        )),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(" 帮助 ");
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn render_history_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect(65, 60, area);
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line<'_>> = if ctx.history.is_empty() {
        vec![Line::from(Span::styled(
            " 暂无连接历史",
            Style::default().fg(theme.yellow),
        ))]
    } else {
        ctx.history
            .iter()
            .enumerate()
            .map(|(i, h)| Line::from(format!(" {:2}. {:<18} {}", i + 1, h.name, h.host)))
            .collect()
    };
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " 按任意键返回...",
        Style::default().fg(theme.cyan),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(" 最近连接 ");
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn render_theme_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect(50, 68, area);
    frame.render_widget(Clear, popup);

    let mut lines = Vec::new();
    for (idx, name) in THEME_NAMES.iter().enumerate() {
        let palette = ThemePalette::by_name(name).unwrap_or_default();
        let selected = idx == ctx.theme_cursor;
        let marker = if selected { "▸" } else { " " };
        let style = if selected {
            Style::default()
                .fg(theme.bold)
                .bg(theme.sel_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.white)
        };
        lines.push(Line::from(Span::styled(
            format!(" {marker} {:<12} ({})", palette.name, palette.label),
            style,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " ↑↓ 实时预览  Enter 保存  ESC 取消",
        Style::default().fg(theme.cyan),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(" 选择主题 ");
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn render_form_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect(72, 76, area);
    frame.render_widget(Clear, popup);

    let Some(form) = ctx.form else {
        return;
    };

    let title = if form.edit_id.is_some() {
        " 编辑节点 "
    } else {
        " 添加新节点 "
    };

    let mut lines = Vec::new();
    for (idx, field) in FormField::ALL.iter().enumerate() {
        let is_focus = idx == form.focused;
        let marker = if is_focus { "▸" } else { " " };
        let raw_val = &form.values[idx];
        let shown = if *field == FormField::Pass && !form.editing && !raw_val.is_empty() {
            if raw_val.starts_with("(env:") || raw_val.starts_with("${") {
                raw_val.clone()
            } else {
                "********".to_string()
            }
        } else if raw_val.is_empty() {
            "(空)".to_string()
        } else {
            raw_val.clone()
        };

        let style = if is_focus {
            Style::default()
                .fg(theme.bold)
                .bg(theme.sel_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.white)
        };
        let suffix = if is_focus && form.editing { "█" } else { "" };
        lines.push(Line::from(Span::styled(
            format!(" {marker} {:<9}: {}{}", field.label(), shown, suffix),
            style,
        )));
    }
    lines.push(Line::from(""));
    if let Some(err) = &form.error {
        lines.push(Line::from(Span::styled(
            format!(" 错误: {err}"),
            Style::default().fg(theme.red),
        )));
    }
    lines.push(Line::from(Span::styled(
        " ↑↓/Tab 切换字段  Enter 编辑/确认字段  Ctrl+S 保存  ESC 取消",
        Style::default().fg(theme.cyan),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(title);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn render_io_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect(72, 55, area);
    frame.render_widget(Clear, popup);

    let Some(io) = ctx.io_prompt else {
        return;
    };

    let mut lines = vec![
        Line::from(Span::styled(
            format!(" {}", io.prompt),
            Style::default().fg(theme.yellow),
        )),
        Line::from(""),
    ];
    if let Some(out) = &io.output_preview {
        lines.push(Line::from(out.as_str()));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " 按任意键返回...",
            Style::default().fg(theme.cyan),
        )));
    } else {
        lines.push(Line::from(format!(" > {}█", io.input)));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Enter 确认  ESC 取消",
            Style::default().fg(theme.cyan),
        )));
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(format!(" {} ", io.title));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}
