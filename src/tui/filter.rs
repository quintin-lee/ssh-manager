use crate::t;
use crate::config::model::{node_matches_filter, Node};
use crate::probe::ProbeStatus;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    Group,
    Name,
    Status,
}

impl SortMode {
    pub fn next(self) -> Self {
        match self {
            Self::Group => Self::Name,
            Self::Name => Self::Status,
            Self::Status => Self::Group,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Group => t!("tui.filter_group_label"),
            Self::Name => t!("tui.filter_name_label"),
            Self::Status => t!("tui.filter_status_label"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleNode {
    pub original_id: usize,
    pub node: Node,
}

fn status_rank(status: ProbeStatus) -> u8 {
    match status {
        ProbeStatus::Up => 0,
        ProbeStatus::Checking => 1,
        ProbeStatus::Disabled => 2,
        ProbeStatus::Down => 3,
    }
}

pub fn collect_group_counts(nodes: &[Node]) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for node in nodes {
        *counts.entry(node.group.clone()).or_insert(0) += 1;
    }
    let mut groups: Vec<(String, usize)> = counts.into_iter().collect();
    groups.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    groups
}

pub fn cycle_group_filter(nodes: &[Node], current: Option<&str>, forward: bool) -> Option<String> {
    let groups = collect_group_counts(nodes);
    if groups.is_empty() {
        return None;
    }
    match current {
        None => {
            if forward {
                Some(groups[0].0.clone())
            } else {
                Some(groups[groups.len() - 1].0.clone())
            }
        }
        Some(cur) => {
            let Some(pos) = groups.iter().position(|(g, _)| g == cur) else {
                return Some(groups[0].0.clone());
            };
            if forward {
                if pos + 1 < groups.len() {
                    Some(groups[pos + 1].0.clone())
                } else {
                    None
                }
            } else if pos == 0 {
                None
            } else {
                Some(groups[pos - 1].0.clone())
            }
        }
    }
}

pub fn build_visible_nodes(
    nodes: &[Node],
    filter_key: &str,
    sort_mode: SortMode,
    statuses: &HashMap<usize, ProbeStatus>,
) -> Vec<VisibleNode> {
    build_visible_nodes_in_group(nodes, filter_key, None, sort_mode, statuses)
}

pub fn build_visible_nodes_in_group(
    nodes: &[Node],
    filter_key: &str,
    group_filter: Option<&str>,
    sort_mode: SortMode,
    statuses: &HashMap<usize, ProbeStatus>,
) -> Vec<VisibleNode> {
    let mut visible: Vec<VisibleNode> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| node_matches_filter(n, filter_key, group_filter))
        .map(|(idx, n)| VisibleNode {
            original_id: idx + 1,
            node: n.clone(),
        })
        .collect();

    visible.sort_by(|a, b| match sort_mode {
        SortMode::Group => a
            .node
            .group
            .to_lowercase()
            .cmp(&b.node.group.to_lowercase())
            .then_with(|| a.node.name.to_lowercase().cmp(&b.node.name.to_lowercase()))
            .then_with(|| a.original_id.cmp(&b.original_id)),
        SortMode::Name => a
            .node
            .name
            .to_lowercase()
            .cmp(&b.node.name.to_lowercase())
            .then_with(|| a.original_id.cmp(&b.original_id)),
        SortMode::Status => {
            let sa = statuses
                .get(&a.original_id)
                .copied()
                .unwrap_or(ProbeStatus::Checking);
            let sb = statuses
                .get(&b.original_id)
                .copied()
                .unwrap_or(ProbeStatus::Checking);
            let ord = status_rank(sa).cmp(&status_rank(sb));
            if ord == Ordering::Equal {
                a.node
                    .name
                    .to_lowercase()
                    .cmp(&b.node.name.to_lowercase())
                    .then_with(|| a.original_id.cmp(&b.original_id))
            } else {
                ord
            }
        }
    });

    visible
}

pub fn highlight_byte_ranges(text: &str, filter_key: &str) -> Vec<(usize, usize)> {
    let keywords: Vec<String> = filter_key
        .split_whitespace()
        .filter(|w| !w.starts_with('#') && !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect();
    if keywords.is_empty() {
        return Vec::new();
    }

    let lower = text.to_lowercase();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for kw in keywords {
        if let Some(pos) = lower.find(&kw) {
            let end = pos + kw.len();
            if text.is_char_boundary(pos) && text.is_char_boundary(end) {
                ranges.push((pos, end));
            }
        }
    }
    ranges.sort_by_key(|r| r.0);

    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}
