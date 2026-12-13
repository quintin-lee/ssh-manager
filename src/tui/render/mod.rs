use crate::config::secret::is_secret_reference;
use crate::error::VERSION;
use crate::probe::resolve_probe_target;
use crate::ssh::jump::resolve_jump_chain;
use crate::t;
use crate::tui::filter::{collect_group_counts, highlight_byte_ranges};
use crate::tui::form::FormField;
use crate::tui::input::clamp_char_boundary;
use crate::tui::session::{SplitMode, SplitPane, TabStatus, WorkspaceFocus};
use crate::tui::terminal::render_term_screen;
use crate::tui::theme::THEME_NAMES;
use crate::tui::tree::visible_node_at_row;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub mod layout;
pub mod model;

pub use layout::{
    compute_sidebar_width, compute_terminal_pane_sizes, compute_workspace_layout, WorkspaceLayout,
    SIDEBAR_WIDTH_DEFAULT_PCT, SIDEBAR_WIDTH_MAX_PCT, SIDEBAR_WIDTH_MIN_PCT,
};
pub use model::{
    ActiveTunnelInfo, AppView, AuthPromptKind, AuthPromptModalState, CommandPaletteState,
    CommandSnippet, ConfigFile, HistoryEntry, IoInputMode, IoPromptState, Node, NodeFormState,
    PaletteAction, PaletteItem, ProbeStatus, RenderContext, SessionManager, SnippetAddDraft,
    SnippetsState, SortMode, TextInput, ThemePalette, ToastLevel, TreeRow, TunnelModalState,
    TunnelRow, VisibleNode,
};

/// Display width (CJK counts as 2 columns), used for width budgeting before cropping.
pub fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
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
        return "just now".to_string();
    }
    let diff = now_ts - ts;
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        format!("{} minutes ago", diff / 60)
    } else if diff < 86_400 {
        format!("{} hours ago", diff / 3600)
    } else if diff < 86_400 * 30 {
        format!("{} days ago", diff / 86_400)
    } else {
        format!("{} months ago", diff / (86_400 * 30))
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

pub(crate) fn modal_block<'a>(title: impl AsRef<str> + 'a, theme: &ThemePalette) -> Block<'a> {
    let title = title.as_ref();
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

pub(crate) fn keycap_spans<'a>(
    key: &str,
    label: impl AsRef<str>,
    theme: &ThemePalette,
) -> Vec<Span<'a>> {
    let label = label.as_ref();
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
            Some(ms) => format!("Online (Up · {ms}ms)"),
            None => t!("ui.status_online_up").to_string(),
        },
        ProbeStatus::Down => t!("ui.status.down").to_string(),
        ProbeStatus::Checking => t!("ui.status.checking").to_string(),
        ProbeStatus::Disabled => t!("ui.probe_disabled").to_string(),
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
        AppView::ConfigMenu => render_config_menu(frame, area, ctx, &theme),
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

    let title = format!("Port forwarding tunnel management — {}", state.node_name);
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
            t!("ui.tunnel.no_tunnels"),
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
                    ("●", theme.green, "Running")
                } else {
                    ("○", theme.muted, "Stopped")
                };
                let origin_tag = if row.in_config {
                    t!("ui.tunnel.configured").to_string()
                } else {
                    t!("ui.tunnel.temporary").to_string()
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
            t!("ui.tunnel.add_rule"),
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
        hint_spans.extend(keycap_spans("Enter", t!("ui.tunnel.create_start"), theme));
        hint_spans.extend(keycap_spans("ESC", t!("ui.tunnel.cancel_input"), theme));
    } else {
        hint_spans.extend(keycap_spans("↑↓", t!("ui.tunnel.select"), theme));
        hint_spans.extend(keycap_spans(
            "Enter/Space",
            t!("ui.tunnel.start_stop"),
            theme,
        ));
        hint_spans.extend(keycap_spans("a", t!("ui.tunnel.new"), theme));
        hint_spans.extend(keycap_spans("s", t!("ui.tunnel.save_delete"), theme));
        hint_spans.extend(keycap_spans("d", t!("ui.tunnel.delete"), theme));
        hint_spans.extend(keycap_spans("ESC", t!("ui.tunnel.close"), theme));
    }
    bottom_lines.push(Line::from(hint_spans));
    frame.render_widget(
        Paragraph::new(bottom_lines).style(Style::default().bg(theme.surface)),
        chunks[1],
    );
}

fn render_config_menu(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(70, 60, 56, 74, 18, 22, area);
    frame.render_widget(Clear, popup);

    let Some(state) = ctx.config_menu else {
        return;
    };

    let block = modal_block(t!("ui.config_menu_title"), theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let items = state.item_labels();
    let item_count = items.len();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),                         // title hint
            Constraint::Length(item_count as u16 * 2 + 2), // items
            Constraint::Length(3),                         // help
        ])
        .split(inner);

    // 帮助文本
    let help_text = Span::styled(t!("ui.config_menu_help"), Style::default().fg(theme.muted));
    frame.render_widget(Paragraph::new(help_text), chunks[0]);

    // 配置项列表
    let list_items: Vec<ListItem<'_>> = items
        .iter()
        .enumerate()
        .map(|(i, (label, value))| {
            let selected = i == state.cursor;
            let editing = state.editing && selected;
            let row_bg = if selected {
                theme.sel_bg
            } else {
                theme.surface
            };
            let marker = if selected { "▶ " } else { "  " };
            let edit_marker = if editing { " [edit]" } else { "" };

            let val_color = if selected { theme.accent } else { theme.white };

            let spans = vec![
                Span::styled(marker, Style::default().fg(theme.yellow).bg(row_bg)),
                Span::styled(
                    format!("{label}: "),
                    Style::default().fg(theme.muted).bg(row_bg),
                ),
                Span::styled(
                    format!("{}{}", value, edit_marker),
                    Style::default().fg(val_color).bg(row_bg),
                ),
            ];
            ListItem::new(Line::from(spans))
        })
        .collect();

    let list = List::new(list_items).style(Style::default().bg(theme.surface));
    frame.render_widget(list, chunks[1]);

    // 底部提示
    let bottom_text = if state.editing {
        Span::styled(
            "Enter/Space 确认 · Esc 取消编辑 · ←→/h/l 切换选项",
            Style::default().fg(theme.yellow),
        )
    } else {
        Span::styled(
            "↑↓/j/k 选择 · Enter 编辑 · Esc 退出",
            Style::default().fg(theme.muted),
        )
    };
    frame.render_widget(Paragraph::new(bottom_text), chunks[2]);
}

fn render_command_palette_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ctx: &RenderContext<'_>,
    theme: &ThemePalette,
) {
    let popup = centered_rect_bounded(68, 70, 54, 88, 14, 24, area);
    frame.render_widget(Clear, popup);

    let block = modal_block(t!("ui.cmd_panel_title"), theme);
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
            t!("ui.tunnel.search_hint"),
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
            "  No matching commands",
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
                    pad_to_display_width(&truncate_display_width(&item.label, label_w), label_w);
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

    let mut hints = keycap_spans("↑↓", t!("ui.tunnel.select"), theme);
    hints.extend(keycap_spans("Enter", t!("ui.tunnel.search"), theme));
    hints.extend(keycap_spans("ESC", t!("ui.tunnel.close"), theme));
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

    let block = modal_block(t!("ui.snippets_title"), theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let filtered = ctx
        .snippets
        .map(SnippetsState::filtered_indices)
        .unwrap_or_default();
    let items: Vec<ListItem<'_>> = if let Some(state) = ctx.snippets {
        if filtered.is_empty() {
            let empty_msg = if state.items.is_empty() {
                t!("ui.no_snippets")
            } else {
                t!("ui.no_matching_snippets")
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
                        t!("ui.tunnel.builtin").to_string()
                    } else {
                        t!("ui.tunnel.custom").to_string()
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
                t!("ui.tunnel.filter"),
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
            t!("ui.add_snippet"),
            Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD),
        ))];
        let title_mark = if !draft.editing_command { "▎ " } else { "  " };
        let cmd_mark = if draft.editing_command { "▎ " } else { "  " };
        let mut title_spans = vec![Span::styled(
            format!("{title_mark}Name: "),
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
            format!("{cmd_mark}Command: "),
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
        let mut hints = keycap_spans("Tab", t!("ui.tunnel.switch_field"), theme);
        hints.extend(keycap_spans("Enter", t!("ui.tunnel.search"), theme));
        hints.extend(keycap_spans("ESC", t!("ui.tunnel.cancel"), theme));
        lines.push(Line::from(hints));
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().bg(theme.surface)),
            chunks[2],
        );
    } else {
        let mut hints = keycap_spans("↑↓", t!("ui.tunnel.select"), theme);
        hints.extend(keycap_spans("/", t!("ui.tunnel.search"), theme));
        hints.extend(keycap_spans("Enter", t!("ui.tunnel.send_tab"), theme));
        hints.extend(keycap_spans("b", t!("ui.tunnel.broadcast"), theme));
        hints.extend(keycap_spans("Tab", t!("ui.tunnel.broadcast_bar"), theme));
        hints.extend(keycap_spans("a/d", t!("ui.tunnel.add_delete"), theme));
        hints.extend(keycap_spans("ESC", t!("ui.tunnel.close"), theme));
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
            let mut hints = keycap_spans("y/Enter", t!("ui.trust_save"), theme);
            hints.extend(keycap_spans(
                "n/ESC",
                t!("ui.trust_reject_disconnect"),
                theme,
            ));
            (
                t!("ui.tofu.title"),
                vec![
                    Line::from(Span::styled(
                        t!(
                            "ui.tofu.first_connect",
                            "host",
                            host,
                            "port",
                            &port.to_string()
                        ),
                        Style::default()
                            .fg(theme.yellow)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    kv_line(t!("ui.label.key_type"), key_type, theme.cyan, theme),
                    kv_line(
                        t!("ui.label.sha256_fingerprint"),
                        fingerprint,
                        theme.bold,
                        theme,
                    ),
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

            let mut hints = keycap_spans("Enter", t!("ui.submit"), theme);
            if is_secret {
                hints.extend(keycap_spans(
                    "Ctrl+T",
                    if prompt_state.reveal_secret {
                        t!("ui.hide")
                    } else {
                        t!("ui.show")
                    },
                    theme,
                ));
            }
            hints.extend(keycap_spans("Ctrl+U", t!("ui.clear"), theme));
            hints.extend(keycap_spans("ESC", t!("ui.cancel"), theme));

            (
                if is_secret {
                    t!("ui.ssh_credential_input")
                } else {
                    t!("ui.ssh_interactive_auth")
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
            t!(
                "ui.connecting_node_title",
                "host",
                &c.node.name,
                "addr",
                &c.node.host,
                "port",
                &c.node.port.to_string()
            ),
            spinner_for(c.started_at),
            c.started_at.elapsed().as_secs(),
        ),
        None => (t!("ui.connecting").to_string(), SPINNER_FRAMES[0], 0),
    };
    let text = vec![
        ratatui::text::Line::from(""),
        ratatui::text::Line::from(Span::styled(
            format!("{spin}  {title}"),
            Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
        )),
        ratatui::text::Line::from(""),
        ratatui::text::Line::from(Span::styled(
            t!(
                "ui.connecting_detail",
                "elapsed_secs",
                &elapsed_secs.to_string()
            ),
            Style::default().fg(theme.muted),
        )),
        ratatui::text::Line::from(""),
        ratatui::text::Line::from(keycap_spans("ESC", t!("ui.cancel_connection"), theme)),
    ];
    let block = Block::default()
        .title(Span::styled(
            t!("ui.ssh_connection"),
            Style::default().fg(theme.bold),
        ))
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

/// Calculate a sub-rectangle centered within the given area.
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
            t!("ui.delete_mode"),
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
        Span::styled(t!("ui.nodes"), Style::default().fg(theme.muted)),
        Span::styled(
            t!("ui.nodes_online", "up_count", &up_count.to_string()),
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
            t!("ui.search"),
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
            t!("ui.search_shortcut"),
            Style::default().fg(theme.muted),
        ));
    } else {
        title_spans.push(Span::styled(
            t!("ui.filter", "filter_key", &ctx.filter_key),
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
        t!("ui.node_list"),
        Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
    )];

    let groups = collect_group_counts(&ctx.cfg.nodes);
    if groups.is_empty() {
        return Line::from(spans);
    }

    let node_list_label = t!("ui.node_list");
    let mut used = UnicodeWidthStr::width(node_list_label.as_str()) + 2;
    let mut tabs: Vec<(Option<String>, String, bool)> = Vec::with_capacity(groups.len() + 1);
    tabs.push((
        None,
        t!("ui.all_nodes", "count", &ctx.total_nodes.to_string()),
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
                t!(
                    "ui.group_online",
                    "icon",
                    icon,
                    "group",
                    group,
                    "up_count",
                    &up_count.to_string(),
                    "total",
                    &total.to_string()
                ),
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
                t!(
                    "ui.group_filter",
                    "grp",
                    grp,
                    "grp_up",
                    &grp_up.to_string(),
                    "grp_total",
                    &grp_total.to_string()
                ),
                Style::default()
                    .fg(group_badge_color(grp, theme))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        None => {
            spans.push(Span::styled(
                t!("ui.group_count", "count", &groups.len().to_string()),
                Style::default().fg(theme.muted),
            ));
        }
    }
    spans.push(Span::styled("│", Style::default().fg(theme.border)));
    spans.push(Span::styled(
        t!("ui.theme", "name", &theme.label),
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
            t!("ui.no_nodes_hint")
        } else {
            t!("ui.no_matching_nodes_hint")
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
    spans.push(Span::styled(t!("ui.details"), insp_style));
    spans.push(Span::styled(" ", Style::default().bg(theme.surface)));

    // 计算每个标签页的连接编号，用于区分同一服务器的多个连接
    let mut conn_counts: std::collections::HashMap<(String, String, u16), usize> =
        std::collections::HashMap::new();
    let mut conn_numbers: Vec<Option<usize>> = Vec::with_capacity(sessions.tabs.len());
    for tab in sessions.tabs.iter() {
        let key = (tab.node.name.clone(), tab.node.host.clone(), tab.node.port);
        let count = conn_counts.entry(key.clone()).or_insert(0);
        *count += 1;
        let n = *count;
        conn_numbers.push(if n > 1 { Some(n) } else { None });
    }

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
        // 当同一服务器有多个连接时，添加连接编号后缀
        let conn_suffix = conn_numbers[idx]
            .map(|n| format!(" {}", t!("tui.multi_conn_suffix", "conn", n.to_string())))
            .unwrap_or_default();
        spans.push(Span::styled(" ", Style::default().bg(tab_bg)));
        spans.push(Span::styled(
            status_dot,
            Style::default()
                .fg(if is_focused { theme.bg } else { dot_color })
                .bg(tab_bg),
        ));
        spans.push(Span::styled(
            format!(
                " {}: {}{} {} ",
                idx + 1,
                tab.node.name,
                unread_mark,
                conn_suffix.trim()
            ),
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
            t!("ui.connecting_status", "secs", &secs.to_string())
        }
        TabStatus::Active => {
            if tab.auto_reconnect {
                t!("ui.online_auto_reconnect").to_string()
            } else {
                "Online".to_string()
            }
        }
        TabStatus::Exited(code) => {
            if let Some(next_at) = tab.next_reconnect_at {
                let rem = next_at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs();
                t!(
                    "ui.tab_exited_reconnect",
                    "code",
                    code.to_string(),
                    "count",
                    (tab.reconnect_attempts + 1).to_string(),
                    "secs",
                    rem.to_string()
                )
            } else {
                format!("Exited({code}) · Enter/r to reconnect · Ctrl+W to close")
            }
        }
        TabStatus::Error(err) => {
            if let Some(next_at) = tab.next_reconnect_at {
                let rem = next_at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs();
                t!(
                    "ui.reconnect_error",
                    "err",
                    err,
                    "attempts",
                    &(tab.reconnect_attempts + 1).to_string(),
                    "rem",
                    &rem.to_string()
                )
            } else {
                t!("ui.reconnect_simple", "err", err)
            }
        }
    };
    let scroll_note = if tab.screen.view_offset() > 0 {
        t!(
            "ui.scrollback",
            "count",
            &tab.screen.view_offset().to_string()
        )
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
            t!("ui.no_match").to_string()
        } else {
            String::new()
        };
        if cm.search_typing {
            t!(
                "ui.search_match",
                "query",
                &cm.search_query,
                "match_info",
                &match_info
            )
        } else if cm.anchor.is_some() {
            t!("ui.copy_mode_selection", "match_info", &match_info)
        } else {
            t!("ui.copy_mode", "match_info", &match_info)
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
        let conn_title = t!(
            "ui.connecting_node",
            "spin",
            &spin,
            "name",
            &tab.node.name,
            "host",
            &tab.node.host,
            "port",
            &tab.node.port.to_string()
        );
        let msg = vec![
            Line::from(""),
            Line::from(Span::styled(
                conn_title,
                Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                format!("Establishing SSH session and authentication ({secs}s)…  Press ESC or Ctrl+W to cancel"),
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
        " \\ Hide sidebar "
    } else {
        " \\ Show sidebar "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border).bg(theme.surface))
        .style(Style::default().bg(theme.surface))
        .title(Span::styled(
            " Session details & topology ",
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
                    Span::styled(t!("ui.group_name"), Style::default().fg(theme.muted)),
                    Span::styled(
                        group.clone(),
                        Style::default().fg(grp_color).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(t!("ui.node_stats"), Style::default().fg(theme.muted)),
                    Span::styled(
                        t!("ui.node_count", "count", &total.to_string()),
                        Style::default().fg(theme.bold).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        t!("ui.online", "up_count", &up_count.to_string()),
                        Style::default().fg(theme.green),
                    ),
                    Span::styled(
                        t!(
                            "ui.offline",
                            "count",
                            &(total.saturating_sub(*up_count)).to_string()
                        ),
                        Style::default().fg(theme.muted),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(t!("ui.expand_status"), Style::default().fg(theme.muted)),
                    Span::styled(
                        if *collapsed {
                            t!("ui.collapsed")
                        } else {
                            t!("ui.expanded")
                        },
                        Style::default().fg(theme.yellow),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    " Nodes in group overview",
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
            let mut hints = keycap_spans("Enter/Space", t!("ui.expand_collapse"), theme);
            hints.extend(keycap_spans("→", t!("ui.enter_group"), theme));
            hints.extend(keycap_spans("a", t!("ui.add_node"), theme));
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
            let auth_str = match n.auth_type {
                crate::config::model::AuthType::Key => t!("ui.auth_key"),
                crate::config::model::AuthType::Pass => t!("ui.auth_pass"),
            };

            let mut lines = vec![
                kv_line(
                    t!("ui.node"),
                    &format!("{}  (#{})", n.name, v.original_id),
                    theme.bold,
                    theme,
                ),
                kv_line(
                    t!("ui.group"),
                    &n.group,
                    group_badge_color(&n.group, theme),
                    theme,
                ),
                kv_line(
                    t!("ui.address"),
                    &format!("{}@{}:{}", n.user, n.host, n.port),
                    theme.green,
                    theme,
                ),
                kv_line(t!("ui.status_label"), &probe_desc, status_color, theme),
                kv_line(t!("ui.auth_type"), &auth_str, theme.magenta, theme),
                kv_line(
                    t!("ui.keypath"),
                    if n.keypath.is_empty() {
                        "-"
                    } else {
                        &n.keypath
                    },
                    theme.white,
                    theme,
                ),
                kv_line(
                    t!("ui.tags"),
                    if n.tags.is_empty() { "-" } else { &n.tags },
                    theme.cyan,
                    theme,
                ),
                Line::from(""),
                Line::from(Span::styled(
                    t!("ui.conn_topology"),
                    Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
                )),
            ];

            match resolve_jump_chain(ctx.cfg, n) {
                Ok(hops) if hops.is_empty() => {
                    lines.push(Line::from(vec![
                        Span::styled(t!("ui.local"), Style::default().fg(theme.muted)),
                        Span::styled("───▶ ", Style::default().fg(theme.accent)),
                        Span::styled(
                            format!("{} ({}:{})", n.name, n.host, n.port),
                            Style::default()
                                .fg(theme.green)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(t!("ui.direct"), Style::default().fg(theme.muted)),
                    ]));
                }
                Ok(hops) => {
                    let mut chain_spans = vec![Span::styled(
                        t!("ui.local_node"),
                        Style::default().fg(theme.muted),
                    )];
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
                        format!("  ⚠ Jump config error: {err}"),
                        Style::default().fg(theme.red),
                    )));
                }
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                t!("ui.recent"),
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
                    t!("ui.no_history_conn"),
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
            let mut action_hints = keycap_spans("Enter", t!("ui.connect_short"), theme);
            action_hints.extend(keycap_spans("Alt+F", "SFTP", theme));
            action_hints.extend(keycap_spans("Ctrl+P", t!("ui.cmd_panel"), theme));
            action_hints.extend(keycap_spans("e", t!("ui.edit"), theme));
            action_hints.extend(keycap_spans("c", t!("ui.clone"), theme));
            action_hints.extend(keycap_spans("d", t!("ui.delete"), theme));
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
                    "  No nodes to preview — press 'a' to add node, or press ESC to reset filter",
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
                    format!(
                        " Command broadcast bar (will be sent to {active_cnt} active sessions) "
                    ),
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
            spans.extend(keycap_spans("Enter", t!("ui.broadcast_short"), theme));
            spans.extend(keycap_spans("ESC", t!("ui.exit_broadcast"), theme));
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
                t!(
                    "ui.terminal_focus",
                    "name",
                    &tab.node.name,
                    "host",
                    &tab.node.host,
                    "port",
                    &tab.node.port.to_string()
                ),
            )
        } else {
            ("○", theme.muted, t!("ui.no_active_terminal").to_string())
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
                    t!(
                        "ui.group_online",
                        "icon",
                        icon,
                        "group",
                        group,
                        "up_count",
                        &up_count.to_string(),
                        "total",
                        &total.to_string()
                    ),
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
            None => ("○", theme.muted, t!("ui.no_selected_node").to_string()),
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
            ("Enter", t!("ui.filter_lock")),
            ("↑↓", t!("ui.select")),
            ("←→/Ctrl+U", t!("ui.edit_field")),
            ("ESC", t!("ui.clear_exit")),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    } else if is_terminal_focus {
        let hints = vec![
            ("F2/Ctrl+B".to_string(), t!("ui.sidebar")),
            ("Alt+F/F11".to_string(), "SFTP".to_string()),
            ("Alt+K".to_string(), t!("ui.cmd_panel").to_string()),
            ("Alt+-/=".to_string(), t!("ui.col_width")),
            ("Alt+1-9".to_string(), t!("ui.switch_tab")),
            ("F3/Alt+X".to_string(), t!("ui.split_pane")),
            ("F7/Alt+/".to_string(), t!("ui.search_short")),
            ("F8/Alt+V".to_string(), t!("ui.copy")),
            ("F9/Alt+S".to_string(), t!("ui.snippets")),
            ("F6".to_string(), t!("ui.broadcast_short")),
            ("Alt+M".to_string(), t!("ui.mouse")),
            ("Ctrl+W".to_string(), t!("ui.close_tab")),
            ("Alt+0".to_string(), t!("ui.details_short")),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    } else if ctx
        .sessions
        .is_some_and(|s| s.focus == WorkspaceFocus::Sidebar)
    {
        let hints = vec![
            ("Enter".to_string(), t!("ui.connect_short")),
            ("Alt+F".to_string(), "SFTP".to_string()),
            ("Ctrl+P".to_string(), "Command".to_string()),
            ("< >".to_string(), t!("ui.col_width")),
            ("/".to_string(), t!("ui.search_short")),
            ("Tab/[]".to_string(), t!("ui.split_pane")),
            ("a/e/c/d".to_string(), t!("ui.add_edit_clone")),
            ("o".to_string(), t!("ui.native_pty")),
            ("s".to_string(), t!("ui.sort")),
            ("r".to_string(), t!("ui.history")),
            ("t".to_string(), t!("ui.theme_short")),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    } else {
        let hints = vec![
            ("Enter".to_string(), t!("ui.connect_short")),
            ("Alt+F".to_string(), "SFTP".to_string()),
            ("Ctrl+P".to_string(), "Command".to_string()),
            ("< >".to_string(), t!("ui.col_width")),
            ("/".to_string(), t!("ui.search_short")),
            ("Tab/[]".to_string(), t!("ui.split_pane")),
            ("a/e/c/d".to_string(), t!("ui.add_edit_clone")),
            ("o".to_string(), t!("ui.native_pty")),
            ("s".to_string(), t!("ui.sort")),
            ("r".to_string(), t!("ui.history")),
            ("t".to_string(), t!("ui.theme_short")),
            ("F5".to_string(), t!("ui.probe_short")),
            ("h".to_string(), t!("ui.help")),
            ("q".to_string(), t!("ui.quit")),
        ];
        append_fitted_keycap_hints(&mut spans, &hints, avail, theme);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

fn append_fitted_keycap_hints<'a, K: AsRef<str> + Clone, V: AsRef<str> + Clone>(
    spans: &mut Vec<Span<'a>>,
    hints: &[(K, V)],
    avail: usize,
    theme: &ThemePalette,
) {
    let mut cur_w = 0usize;
    for (idx, (key, label)) in hints.iter().enumerate() {
        let item_w =
            UnicodeWidthStr::width(key.as_ref()) + 2 + UnicodeWidthStr::width(label.as_ref()) + 2;
        if idx > 0 && cur_w + item_w > avail {
            if cur_w + 2 <= avail {
                spans.push(Span::styled("…", Style::default().fg(theme.muted)));
            }
            break;
        }
        spans.extend(keycap_spans(key.as_ref(), label.as_ref(), theme));
        cur_w += item_w;
    }
}

fn kv_line<'a>(
    label: impl AsRef<str>,
    value: &str,
    value_color: Color,
    theme: &ThemePalette,
) -> Line<'a> {
    let label = label.as_ref();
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

    let mut preview_hints = keycap_spans("Enter", t!("ui.preview_connect"), theme);
    preview_hints.extend(keycap_spans("e", t!("ui.edit"), theme));
    preview_hints.extend(keycap_spans("c", t!("ui.clone"), theme));
    preview_hints.extend(keycap_spans("ESC", t!("ui.preview_close"), theme));

    let lines = vec![
        kv_line("ID", &format!("#{}", v.original_id), theme.accent, theme),
        kv_line("Name", &n.name, theme.bold, theme),
        kv_line(t!("ui.group"), &n.group, theme.blue, theme),
        kv_line(
            t!("ui.address"),
            &format!("{}@{}:{}", n.user, n.host, n.port),
            theme.green,
            theme,
        ),
        kv_line(
            t!("ui.status_label"),
            &format!("{status_dot} {status_text}"),
            status_color,
            theme,
        ),
        kv_line(
            t!("ui.auth_type"),
            n.auth_type.as_str(),
            theme.magenta,
            theme,
        ),
        kv_line(
            t!("ui.keypath"),
            if n.keypath.is_empty() {
                "-"
            } else {
                &n.keypath
            },
            theme.white,
            theme,
        ),
        kv_line(
            t!("ui.jump"),
            n.jump.as_deref().filter(|s| !s.is_empty()).unwrap_or("-"),
            theme.yellow,
            theme,
        ),
        kv_line(
            t!("ui.probe"),
            n.probe.map(|p| p.as_str()).unwrap_or("auto(tcp)"),
            theme.cyan,
            theme,
        ),
        kv_line(
            t!("ui.tags"),
            if n.tags.is_empty() { "-" } else { &n.tags },
            theme.cyan,
            theme,
        ),
        Line::from(""),
        Line::from(preview_hints),
    ];

    let block = modal_block(t!("ui.node_preview"), theme);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn help_row<'a>(
    k1: impl AsRef<str>,
    d1: impl AsRef<str>,
    k2: impl AsRef<str>,
    d2: impl AsRef<str>,
    theme: &ThemePalette,
) -> Line<'a> {
    let k1 = k1.as_ref();
    let d1 = d1.as_ref();
    let k2 = k2.as_ref();
    let d2 = d2.as_ref();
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
            t!("ui.help_title", "VERSION", VERSION),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            t!("ui.nav_filter"),
            Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
        )),
        help_row(
            "↑↓ / jk / PgUp",
            t!("ui.help_select"),
            "g G / Home End",
            t!("ui.help_jump_end"),
            theme,
        ),
        help_row(
            "Enter / Shift+↵",
            t!("ui.help_smart_connect"),
            "/ / Ctrl+F",
            t!("ui.help_search_group"),
            theme,
        ),
        help_row(
            "Tab / [ ]",
            t!("ui.help_cycle_group"),
            "←→ / Space",
            t!("ui.help_fold_expand"),
            theme,
        ),
        help_row(
            "\\ / F2 / Ctrl+B",
            t!("ui.help_sidebar_toggle"),
            "Alt+1-9 / ←→",
            t!("ui.help_switch_tab"),
            theme,
        ),
        help_row(
            "F3 / Alt+P / X",
            t!("ui.help_split"),
            "< > 0 / Alt+- =",
            t!("ui.help_col_width"),
            theme,
        ),
        help_row(
            "F6 / Ctrl+W / M",
            t!("ui.help_broadcast"),
            "Alt+0 / F4 / ShPg",
            t!("ui.help_details"),
            theme,
        ),
        help_row(
            "F7 / Alt+/",
            t!("ui.help_terminal_search"),
            "F8 / Alt+V",
            t!("ui.help_selection_copy"),
            theme,
        ),
        help_row(
            "F9 / Alt+S",
            "Command snippets (/ a d)",
            "F10 / F11 Alt+F",
            t!("ui.help_export_sftp"),
            theme,
        ),
        help_row(
            "ESC / Ctrl+C",
            t!("ui.help_clear"),
            "Alt+K",
            t!("ui.open_cmd_panel"),
            theme,
        ),
        Line::from(""),
        Line::from(Span::styled(
            t!("ui.node_mgmt_view"),
            Style::default().fg(theme.cyan).add_modifier(Modifier::BOLD),
        )),
        help_row(
            "a / e / c",
            t!("ui.help_add_edit_clone"),
            "d / u",
            t!("ui.help_delete_undo"),
            theme,
        ),
        help_row(
            "p / s / F5",
            t!("ui.help.preview_sort_probe"),
            "r / t",
            t!("ui.help_history_theme"),
            theme,
        ),
        help_row(
            "x / i",
            t!("ui.help_export_import"),
            "h / q",
            t!("ui.help_modal"),
            theme,
        ),
        Line::from(""),
        Line::from(Span::styled(
            t!("ui.form_hint"),
            Style::default().fg(theme.yellow),
        )),
        Line::from(""),
        Line::from(keycap_spans("Any key", t!("ui.return_to_list"), theme)),
    ];

    let block = modal_block(t!("ui.help_modal"), theme);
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

    let block = modal_block(t!("ui.recent_connections"), theme);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(2)])
        .split(inner);

    if ctx.history.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                t!("ui.no_history_conn"),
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
        hint_spans.extend(keycap_spans("↑↓", t!("ui.theme_select"), theme));
        hint_spans.extend(keycap_spans("Enter", t!("ui.preview_connect"), theme));
    }
    hint_spans.extend(keycap_spans("ESC", t!("ui.preview_close"), theme));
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

    let block = modal_block(t!("ui.modal_select_theme"), theme);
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
                format!("{} ", pad_to_display_width(&palette.label, 11)),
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
    hint_spans.extend(keycap_spans("↑↓", t!("ui.live_preview"), theme));
    hint_spans.extend(keycap_spans("Enter", t!("ui.theme_save"), theme));
    hint_spans.extend(keycap_spans("ESC", t!("ui.theme_cancel"), theme));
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
        t!("ui.theme_edit_node")
    } else {
        t!("ui.theme_add_node")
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
                format!("{}: ", pad_to_display_width(&field.label(), 9)),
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
                    "  [Ctrl+T toggle]",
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
                    t!("ui.theme_auto").to_string()
                } else {
                    t!("ui.theme_empty").to_string()
                }
            } else {
                raw_val.clone()
            };
            spans.push(Span::styled(shown, val_style));
            if is_focus {
                if field.is_choice() {
                    spans.push(Span::styled(
                        t!("ui.theme_switch"),
                        Style::default().fg(theme.muted).bg(row_bg),
                    ));
                } else if matches!(
                    field,
                    FormField::Group | FormField::Jump | FormField::Keypath
                ) {
                    spans.push(Span::styled(
                        t!("ui.theme_candidate"),
                        Style::default().fg(theme.muted).bg(row_bg),
                    ));
                } else if *field == FormField::Pass {
                    spans.push(Span::styled(
                        "  [Ctrl+T toggle]",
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
        hint_spans.extend(keycap_spans("←→/↑↓", t!("ui.theme_cursor_field"), theme));
        hint_spans.extend(keycap_spans("Ctrl+T", "toggle", theme));
        hint_spans.extend(keycap_spans("Enter", t!("ui.theme_done"), theme));
        hint_spans.extend(keycap_spans("Ctrl+S", t!("ui.theme_save"), theme));
    } else {
        hint_spans.extend(keycap_spans("↑↓/←→", t!("ui.theme_switch_select"), theme));
        let input_key = t!("ui.form_input_key");
        let input_label = t!("ui.form_input_label");
        hint_spans.extend(keycap_spans(&input_key, input_label.as_str(), theme));
        hint_spans.extend(keycap_spans("Ctrl+T", "toggle", theme));
        hint_spans.extend(keycap_spans("Ctrl+S", t!("ui.theme_save"), theme));
        hint_spans.extend(keycap_spans("ESC", t!("ui.theme_exit"), theme));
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
        lines.push(Line::from(keycap_spans("Any key", "Return", theme)));
    } else if matches!(
        io.mode,
        IoInputMode::ChooseExport | IoInputMode::ChooseImport
    ) {
        let keys_hint = if io.mode == IoInputMode::ChooseExport {
            "1-4"
        } else {
            "1-3"
        };
        let mut hints = keycap_spans(keys_hint, t!("ui.theme_select"), theme);
        hints.extend(keycap_spans("ESC", t!("ui.theme_cancel"), theme));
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
        let mut hints = keycap_spans("Enter", t!("ui.theme_confirm"), theme);
        hints.extend(keycap_spans("Ctrl+U", t!("ui.theme_clear"), theme));
        hints.extend(keycap_spans("ESC", t!("ui.theme_cancel"), theme));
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
