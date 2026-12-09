use crate::probe::ProbeStatus;
use crate::tui::filter::{SortMode, VisibleNode};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum TreeRow {
    GroupHeader {
        group: String,
        total: usize,
        up_count: usize,
        collapsed: bool,
    },
    Node {
        visible: VisibleNode,
        shortcut_num: Option<usize>,
        in_tree_group: bool,
        is_last_in_group: bool,
    },
}

pub fn build_tree_rows(
    visible: &[VisibleNode],
    statuses: &HashMap<usize, ProbeStatus>,
    collapsed_groups: &HashSet<String>,
    sort_mode: SortMode,
    auto_expand: bool,
) -> Vec<TreeRow> {
    if visible.is_empty() {
        return Vec::new();
    }

    if sort_mode != SortMode::Group {
        return visible
            .iter()
            .enumerate()
            .map(|(idx, v)| TreeRow::Node {
                visible: v.clone(),
                shortcut_num: (idx < 9).then_some(idx + 1),
                in_tree_group: false,
                is_last_in_group: false,
            })
            .collect();
    }

    let mut rows = Vec::with_capacity(visible.len() + 8);
    let mut shortcut_counter = 0usize;
    let mut i = 0usize;
    while i < visible.len() {
        let group = visible[i].node.group.clone();
        let mut j = i + 1;
        while j < visible.len() && visible[j].node.group == group {
            j += 1;
        }

        let slice = &visible[i..j];
        let total = slice.len();
        let up_count = slice
            .iter()
            .filter(|v| statuses.get(&v.original_id) == Some(&ProbeStatus::Up))
            .count();
        let collapsed = !auto_expand && collapsed_groups.contains(&group);

        rows.push(TreeRow::GroupHeader {
            group,
            total,
            up_count,
            collapsed,
        });

        if !collapsed {
            for (offset, v) in slice.iter().enumerate() {
                shortcut_counter += 1;
                rows.push(TreeRow::Node {
                    visible: v.clone(),
                    shortcut_num: (shortcut_counter <= 9).then_some(shortcut_counter),
                    in_tree_group: true,
                    is_last_in_group: offset + 1 == total,
                });
            }
        }

        i = j;
    }

    rows
}

pub fn visible_node_at_row(rows: &[TreeRow], row_idx: usize) -> Option<&VisibleNode> {
    match rows.get(row_idx) {
        Some(TreeRow::Node { visible, .. }) => Some(visible),
        _ => None,
    }
}

pub fn nth_shortcut_node(rows: &[TreeRow], zero_based_shortcut: usize) -> Option<&VisibleNode> {
    rows.iter()
        .filter_map(|row| match row {
            TreeRow::Node { visible, .. } => Some(visible),
            TreeRow::GroupHeader { .. } => None,
        })
        .nth(zero_based_shortcut)
}

pub fn find_row_for_node(rows: &[TreeRow], original_id: usize) -> Option<usize> {
    rows.iter().position(|row| match row {
        TreeRow::Node { visible, .. } => visible.original_id == original_id,
        TreeRow::GroupHeader { .. } => false,
    })
}

pub fn find_group_header_row(rows: &[TreeRow], group: &str) -> Option<usize> {
    rows.iter().position(|row| match row {
        TreeRow::GroupHeader { group: g, .. } => g == group,
        TreeRow::Node { .. } => false,
    })
}
