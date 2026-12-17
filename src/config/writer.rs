use crate::config::model::Node;
use crate::error::AppError;
use crate::t;

pub fn format_yaml_scalar(val: &str) -> String {
    if val.is_empty() {
        return "\"\"".to_string();
    }

    let is_radix_int = val.len() > 2
        && matches!(
            val.as_bytes()[..2],
            [b'0', b'x' | b'X' | b'o' | b'O' | b'b' | b'B']
        );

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
        || val.starts_with('|')
        || val.starts_with('>')
        || val.starts_with('+')
        || val.starts_with(char::is_whitespace)
        || val.ends_with(char::is_whitespace)
        || is_radix_int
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
            c if c.is_control() => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn render_node_block(node: &Node) -> String {
    render_node_block_with_layout(node, "\n", 2)
}

fn render_node_block_with_layout(node: &Node, eol: &str, base_indent: usize) -> String {
    let lead = " ".repeat(base_indent);
    let field = " ".repeat(base_indent + 2);
    let mut lines = vec![
        format!("{lead}- name: {}", format_yaml_scalar(&node.name)),
        format!("{field}group: {}", format_yaml_scalar(&node.group)),
        format!("{field}host: {}", format_yaml_scalar(&node.host)),
        format!("{field}port: {}", node.port),
        format!("{field}user: {}", format_yaml_scalar(&node.user)),
        format!("{field}type: {}", node.auth_type.as_str()),
        format!("{field}pass: {}", format_yaml_scalar(&node.pass)),
        format!("{field}keypath: {}", format_yaml_scalar(&node.keypath)),
        format!("{field}tags: {}", format_yaml_scalar(&node.tags)),
    ];
    if let Some(jump) = node.jump.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("{field}jump: {}", format_yaml_scalar(jump.trim())));
    }
    if let Some(probe) = node.probe {
        lines.push(format!("{field}probe: {}", probe.as_str()));
    }
    if let Some(secs) = node.keepalive_secs {
        lines.push(format!("{field}keepalive: {secs}"));
    }
    if !node.forwards.is_empty() {
        lines.push(format!("{field}forwards:"));
        for rule in &node.forwards {
            lines.push(format!("{field}  - {}", format_yaml_scalar(rule)));
        }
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
    header_has_inline_empty: bool,
    list_indent: usize,
    section_insert_line: usize,
    spans: Vec<NodeSpan>,
}

fn parse_nodes_header(line: &str) -> Option<bool> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = line.trim_start().strip_prefix("nodes:")?;
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Some(false);
    }
    for empty_val in ["[]", "null", "~"] {
        if let Some(after) = trimmed.strip_prefix(empty_val) {
            let after_t = after.trim();
            if after_t.is_empty() || after_t.starts_with('#') {
                return Some(true);
            }
        }
    }
    None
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
    let mut header_has_inline_empty = false;
    let mut in_nodes = false;
    let mut list_indent: Option<usize> = None;
    let mut spans: Vec<NodeSpan> = Vec::new();
    let mut current_start: Option<usize> = None;
    let mut current_end: usize = 0;
    let mut section_insert_line = lines.len();

    for (idx, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if !in_nodes {
            if let Some(inline_empty) = parse_nodes_header(line) {
                nodes_header_line = Some(idx);
                header_has_inline_empty = inline_empty;
                in_nodes = true;
                section_insert_line = idx + 1;
            }
            continue;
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

        if is_top_level_key(line) {
            if let Some(start) = current_start.take() {
                spans.push(NodeSpan {
                    start,
                    end: current_end,
                });
            }
            break;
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
        header_has_inline_empty,
        list_indent: list_indent.unwrap_or(2),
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

/// Find the start of a YAML `#` comment, ignoring hashes inside quoted scalars.
fn inline_comment_start(line: &str) -> Option<usize> {
    let mut chars = line.char_indices().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut prev_whitespace = true;
    while let Some((idx, ch)) = chars.next() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                if matches!(chars.peek(), Some((_, '\''))) {
                    chars.next();
                } else {
                    in_single = false;
                }
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' if prev_whitespace => return Some(idx),
                _ => {}
            }
        }
        prev_whitespace = ch.is_whitespace();
    }
    None
}

fn preserved_inline_comment(line: &str) -> String {
    inline_comment_start(line)
        .map(|pos| format!(" {}", &line[pos..]))
        .unwrap_or_default()
}

/// Update or append a top-level scalar key while preserving unrelated lines/comments.
pub fn set_top_level_scalar_preserving_comments(content: &str, key: &str, value: &str) -> String {
    let eol = detect_eol(content);
    let raw_lines = split_lines_preserving(content);
    let mut out: Vec<String> = Vec::with_capacity(raw_lines.len() + 1);
    let mut replaced = false;
    for line in raw_lines {
        if !replaced && is_top_level_key(line) {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix(key) {
                if rest.starts_with(':') {
                    let comment = preserved_inline_comment(line);
                    out.push(format!("{key}: {}{comment}", format_yaml_scalar(value)));
                    replaced = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    if !replaced {
        out.push(format!("{key}: {}", format_yaml_scalar(value)));
    }
    join_lines_with_eol(&out, eol, true)
}

pub fn append_node_preserving_comments(content: &str, node: &Node) -> String {
    let eol = detect_eol(content);
    let raw_lines = split_lines_preserving(content);
    let layout = scan_nodes_layout(&raw_lines);
    let block = render_node_block_with_layout(node, eol, layout.list_indent);
    let block_lines: Vec<String> = block.split(eol).map(str::to_string).collect();

    let Some(hdr_idx) = layout.nodes_header_line else {
        let mut out: Vec<String> = raw_lines.into_iter().map(str::to_string).collect();
        out.push("nodes:".to_string());
        out.extend(block_lines);
        return join_lines_with_eol(&out, eol, true);
    };

    let insert_at = layout.section_insert_line;
    let mut out: Vec<String> = Vec::with_capacity(raw_lines.len() + block_lines.len());
    for (idx, line) in raw_lines.iter().enumerate() {
        if idx == insert_at {
            out.extend(block_lines.iter().cloned());
        }
        if idx == hdr_idx && layout.header_has_inline_empty {
            let comment = preserved_inline_comment(line);
            out.push(format!("nodes:{comment}"));
        } else {
            out.push((*line).to_string());
        }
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
        return Err(AppError::ConfigValidation(
            t!("err.config_validation.node_id_must_start_from_1").to_string(),
        ));
    }
    let eol = detect_eol(content);
    let raw_lines = split_lines_preserving(content);
    let layout = scan_nodes_layout(&raw_lines);
    let span = layout.spans.get(one_based_id - 1).copied().ok_or_else(|| {
        AppError::ConfigValidation(
            t!(
                "err.config_validation.node_not_found",
                "id",
                &one_based_id.to_string()
            )
            .to_string(),
        )
    })?;

    let block = render_node_block_with_layout(node, eol, layout.list_indent);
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
        return Err(AppError::ConfigValidation(
            t!("err.config_validation.node_id_must_start_from_1").to_string(),
        ));
    }
    let eol = detect_eol(content);
    let raw_lines = split_lines_preserving(content);
    let layout = scan_nodes_layout(&raw_lines);
    let span = layout.spans.get(one_based_id - 1).copied().ok_or_else(|| {
        AppError::ConfigValidation(
            t!(
                "err.config_validation.node_not_found",
                "id",
                &one_based_id.to_string()
            )
            .to_string(),
        )
    })?;

    let mut out: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut after_removed = false;
    for (idx, &line) in raw_lines.iter().enumerate() {
        if idx >= span.start && idx < span.end {
            after_removed = true;
            continue;
        }
        let is_blank = line.trim().is_empty();
        if after_removed {
            if is_blank && out.last().is_some_and(|prev| prev.trim().is_empty()) {
                continue;
            }
            if !is_blank {
                after_removed = false;
            }
        }
        out.push(line.to_string());
    }

    Ok(join_lines_with_eol(&out, eol, content.ends_with('\n')))
}
