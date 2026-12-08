use crate::config::model::Node;
use crate::error::AppError;

pub fn format_yaml_scalar(val: &str) -> String {
    if val.is_empty() {
        return "\"\"".to_string();
    }

    let needs_quotes = val.starts_with('-')
        || val.starts_with('?')
        || val.starts_with(':')
        || val.starts_with('#')
        || val.starts_with('*')
        || val.starts_with('&')
        || val.starts_with('!')
        || val.starts_with('%')
        || val.starts_with('@')
        || val.starts_with('`')
        || val.starts_with('{')
        || val.starts_with('[')
        || val.starts_with('"')
        || val.starts_with('\'')
        || val.starts_with(char::is_whitespace)
        || val.ends_with(char::is_whitespace)
        || val.chars().any(|c| {
            matches!(
                c,
                ':' | '#' | '"' | '\'' | '\\' | '\n' | '\r' | '\t' | '{' | '}' | '[' | ']' | ','
            ) || c.is_control()
        })
        || matches!(
            val.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
        )
        || val.parse::<f64>().is_ok();

    if !needs_quotes {
        return val.to_string();
    }

    let mut out = String::with_capacity(val.len() + 2);
    out.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn render_node_block(node: &Node) -> String {
    render_node_block_with_eol(node, "\n")
}

fn render_node_block_with_eol(node: &Node, eol: &str) -> String {
    let mut lines = vec![
        format!("  - name: {}", format_yaml_scalar(&node.name)),
        format!("    group: {}", format_yaml_scalar(&node.group)),
        format!("    host: {}", format_yaml_scalar(&node.host)),
        format!("    port: {}", node.port),
        format!("    user: {}", format_yaml_scalar(&node.user)),
        format!("    type: {}", node.auth_type.as_str()),
        format!("    pass: {}", format_yaml_scalar(&node.pass)),
        format!("    keypath: {}", format_yaml_scalar(&node.keypath)),
        format!("    tags: {}", format_yaml_scalar(&node.tags)),
    ];
    if let Some(jump) = node.jump.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("    jump: {}", format_yaml_scalar(jump.trim())));
    }
    if let Some(probe) = node.probe {
        lines.push(format!("    probe: {}", probe.as_str()));
    }
    lines.join(eol)
}

#[derive(Debug, Clone, Copy)]
struct NodeSpan {
    start: usize,
    end: usize,
}

struct NodesLayout {
    nodes_header_line: Option<usize>,
    section_insert_line: usize,
    spans: Vec<NodeSpan>,
}

fn is_nodes_header(line: &str) -> bool {
    if line.starts_with(char::is_whitespace) {
        return false;
    }
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix("nodes:") {
        let rest_trimmed = rest.trim();
        rest_trimmed.is_empty() || rest_trimmed.starts_with('#')
    } else {
        false
    }
}

fn is_top_level_key(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && !trimmed.starts_with('#') && !line.starts_with(char::is_whitespace)
}

fn list_item_indent(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    if rest.starts_with("- ") || rest == "-" {
        Some(indent)
    } else {
        None
    }
}

fn scan_nodes_layout(lines: &[&str]) -> NodesLayout {
    let mut nodes_header_line = None;
    let mut in_nodes = false;
    let mut list_indent: Option<usize> = None;
    let mut spans: Vec<NodeSpan> = Vec::new();
    let mut current_start: Option<usize> = None;
    let mut current_end: usize = 0;
    let mut section_insert_line = lines.len();

    for (idx, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if !in_nodes {
            if is_nodes_header(line) {
                nodes_header_line = Some(idx);
                in_nodes = true;
                section_insert_line = idx + 1;
            }
            continue;
        }

        if is_top_level_key(line) {
            if let Some(start) = current_start.take() {
                spans.push(NodeSpan {
                    start,
                    end: current_end,
                });
            }
            break;
        }

        if let Some(indent) = list_item_indent(line) {
            let expected = *list_indent.get_or_insert(indent);
            if indent == expected {
                if let Some(start) = current_start.take() {
                    spans.push(NodeSpan {
                        start,
                        end: current_end,
                    });
                }
                current_start = Some(idx);
                current_end = idx + 1;
                section_insert_line = idx + 1;
                continue;
            }
        }

        if current_start.is_some() && !trimmed.is_empty() && !trimmed.starts_with('#') {
            current_end = idx + 1;
            section_insert_line = idx + 1;
        }
    }

    if let Some(start) = current_start {
        spans.push(NodeSpan {
            start,
            end: current_end,
        });
    }

    NodesLayout {
        nodes_header_line,
        section_insert_line,
        spans,
    }
}

fn detect_eol(content: &str) -> &'static str {
    if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn split_lines_preserving<'a>(content: &'a str) -> Vec<&'a str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&'a str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if content.ends_with('\n') && lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

fn join_lines_with_eol(lines: &[String], eol: &str, had_trailing_newline: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join(eol);
    if had_trailing_newline || !out.is_empty() {
        out.push_str(eol);
    }
    out
}

pub fn append_node_preserving_comments(content: &str, node: &Node) -> String {
    let eol = detect_eol(content);
    let block = render_node_block_with_eol(node, eol);
    let block_lines: Vec<String> = block.split(eol).map(str::to_string).collect();

    let raw_lines = split_lines_preserving(content);
    let layout = scan_nodes_layout(&raw_lines);

    if layout.nodes_header_line.is_none() {
        let mut out: Vec<String> = raw_lines.into_iter().map(str::to_string).collect();
        out.push("nodes:".to_string());
        out.extend(block_lines);
        return join_lines_with_eol(&out, eol, true);
    }

    let insert_at = layout.section_insert_line;
    let mut out: Vec<String> = Vec::with_capacity(raw_lines.len() + block_lines.len());
    for (idx, line) in raw_lines.iter().enumerate() {
        if idx == insert_at {
            out.extend(block_lines.iter().cloned());
        }
        out.push((*line).to_string());
    }
    if insert_at >= raw_lines.len() {
        out.extend(block_lines);
    }

    join_lines_with_eol(&out, eol, true)
}

pub fn replace_node_preserving_comments(
    content: &str,
    one_based_id: usize,
    node: &Node,
) -> Result<String, AppError> {
    if one_based_id == 0 {
        return Err(AppError::ConfigValidation("节点 ID 必须从 1 开始".into()));
    }
    let eol = detect_eol(content);
    let raw_lines = split_lines_preserving(content);
    let layout = scan_nodes_layout(&raw_lines);
    let span = layout
        .spans
        .get(one_based_id - 1)
        .copied()
        .ok_or_else(|| AppError::ConfigValidation(format!("未找到第 {one_based_id} 个节点")))?;

    let block = render_node_block_with_eol(node, eol);
    let mut out: Vec<String> = Vec::with_capacity(raw_lines.len());
    out.extend(raw_lines[..span.start].iter().map(|s| (*s).to_string()));
    out.extend(block.split(eol).map(str::to_string));
    out.extend(raw_lines[span.end..].iter().map(|s| (*s).to_string()));

    Ok(join_lines_with_eol(&out, eol, content.ends_with('\n')))
}

pub fn delete_node_preserving_comments(
    content: &str,
    one_based_id: usize,
) -> Result<String, AppError> {
    if one_based_id == 0 {
        return Err(AppError::ConfigValidation("节点 ID 必须从 1 开始".into()));
    }
    let eol = detect_eol(content);
    let raw_lines = split_lines_preserving(content);
    let layout = scan_nodes_layout(&raw_lines);
    let span = layout
        .spans
        .get(one_based_id - 1)
        .copied()
        .ok_or_else(|| AppError::ConfigValidation(format!("未找到第 {one_based_id} 个节点")))?;

    let mut out: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut prev_blank = false;
    for (idx, &line) in raw_lines.iter().enumerate() {
        if idx >= span.start && idx < span.end {
            continue;
        }
        let is_blank = line.trim().is_empty();
        if is_blank && prev_blank {
            continue;
        }
        prev_blank = is_blank;
        out.push(line.to_string());
    }

    Ok(join_lines_with_eol(&out, eol, content.ends_with('\n')))
}
