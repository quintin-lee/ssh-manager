use ssh_manager::config::model::{parse_config_str, AuthType, Node, ProbeMode};
use ssh_manager::config::writer::{
    append_node_preserving_comments, delete_node_preserving_comments, format_yaml_scalar,
    replace_node_preserving_comments,
};

fn sample_node(name: &str) -> Node {
    Node {
        name: name.to_string(),
        group: "Prod".to_string(),
        host: "10.0.0.9".to_string(),
        port: 2222,
        user: "ops".to_string(),
        auth_type: AuthType::Key,
        pass: String::new(),
        keypath: "~/.ssh/id_ed25519".to_string(),
        tags: "prod,web".to_string(),
        jump: Some("bastion".to_string()),
        probe: Some(ProbeMode::Tcp),
        keepalive_secs: None,
        forwards: Vec::new(),
    }
}

#[test]
fn test_append_node_without_trailing_newline_and_preserves_comments() {
    let original = "# Header comment\nnodes:\n  # First server\n  - name: web1\n    host: 10.0.0.1";
    let updated = append_node_preserving_comments(original, &sample_node("web2"));
    assert!(updated.contains("# Header comment"));
    assert!(updated.contains("# First server"));
    let parsed = parse_config_str(&updated).unwrap();
    assert_eq!(parsed.nodes.len(), 2);
    assert_eq!(parsed.nodes[0].name, "web1");
    assert_eq!(parsed.nodes[1].name, "web2");
    assert_eq!(parsed.nodes[1].jump.as_deref(), Some("bastion"));
    assert_eq!(parsed.nodes[1].probe, Some(ProbeMode::Tcp));
}

#[test]
fn test_delete_node_preserves_other_comments_and_collapses_extra_blanks() {
    let original = "\
# Top comment
nodes:
  # Group A
  - name: n1
    host: 10.0.0.1

  # Group B
  - name: n2
    host: 10.0.0.2

  # Group C
  - name: n3
    host: 10.0.0.3
# Bottom comment
";
    let updated = delete_node_preserving_comments(original, 2).unwrap();
    assert!(updated.contains("# Top comment"));
    assert!(updated.contains("# Group A"));
    assert!(updated.contains("# Group C"));
    assert!(updated.contains("# Bottom comment"));
    assert!(!updated.contains("\n\n\n"));
    let parsed = parse_config_str(&updated).unwrap();
    assert_eq!(parsed.nodes.len(), 2);
    assert_eq!(parsed.nodes[0].name, "n1");
    assert_eq!(parsed.nodes[1].name, "n3");
}

#[test]
fn test_replace_node_preserves_surrounding_comments_and_adds_jump_probe() {
    let original = "\
# File header
nodes:
  # Before node 1
  - name: n1
    group: Dev
    host: 10.0.0.1
    port: 22
    user: root
    type: pass
    pass: \"abc\"
    keypath: \"\"
    tags: \"\"
  # Before node 2
  - name: n2
    host: 10.0.0.2
# File footer
";
    let mut edited = sample_node("n1-edited");
    edited.jump = Some("bastion".to_string());
    edited.probe = Some(ProbeMode::None);
    let updated = replace_node_preserving_comments(original, 1, &edited).unwrap();
    assert!(updated.contains("# File header"));
    assert!(updated.contains("# Before node 1"));
    assert!(updated.contains("# Before node 2"));
    assert!(updated.contains("# File footer"));
    let parsed = parse_config_str(&updated).unwrap();
    assert_eq!(parsed.nodes.len(), 2);
    assert_eq!(parsed.nodes[0].name, "n1-edited");
    assert_eq!(parsed.nodes[0].jump.as_deref(), Some("bastion"));
    assert_eq!(parsed.nodes[0].probe, Some(ProbeMode::None));
    assert_eq!(parsed.nodes[1].name, "n2");
}

#[test]
fn test_special_chars_roundtrip_through_serde_yaml() {
    let special = Node {
        name: r#"my:"node\1"#.to_string(),
        group: "Ops:1 #dev".to_string(),
        host: "10.0.0.3".to_string(),
        port: 2222,
        user: "bob".to_string(),
        auth_type: AuthType::Pass,
        pass: r#"p"\s#1:ok"#.to_string(),
        keypath: "".to_string(),
        tags: r#"tag1,中文"#.to_string(),
        jump: None,
        probe: None,
        keepalive_secs: None,
        forwards: Vec::new(),
    };

    let original = "# 中文注释\r\nnodes:\r\n  - name: old\r\n    host: 1.1.1.1\r\n";
    let updated = replace_node_preserving_comments(original, 1, &special).unwrap();
    assert!(updated.contains("# 中文注释"));
    assert!(updated.contains("\r\n"));
    let parsed = parse_config_str(&updated).unwrap();
    assert_eq!(parsed.nodes.len(), 1);
    assert_eq!(parsed.nodes[0], special);

    assert!(format_yaml_scalar("a:b").starts_with('"'));
}

#[test]
fn test_zero_indented_list_and_empty_array_null_nodes_header() {
    let zero_indent = "nodes:\n- name: a\n  host: 1.1.1.1\n- name: b\n  host: 2.2.2.2\n";
    let edited = replace_node_preserving_comments(zero_indent, 1, &sample_node("a-new")).unwrap();
    let parsed = parse_config_str(&edited).unwrap();
    assert_eq!(parsed.nodes.len(), 2);
    assert_eq!(parsed.nodes[0].name, "a-new");
    assert_eq!(parsed.nodes[1].name, "b");

    let deleted = delete_node_preserving_comments(zero_indent, 1).unwrap();
    let parsed_del = parse_config_str(&deleted).unwrap();
    assert_eq!(parsed_del.nodes.len(), 1);
    assert_eq!(parsed_del.nodes[0].name, "b");

    let appended_zero = append_node_preserving_comments(zero_indent, &sample_node("c"));
    let parsed_app_zero = parse_config_str(&appended_zero).unwrap();
    assert_eq!(parsed_app_zero.nodes.len(), 3);

    for hdr in ["nodes: []\n", "nodes: null\n", "nodes: ~\n"] {
        let app = append_node_preserving_comments(hdr, &sample_node("x"));
        let p = parse_config_str(&app).unwrap();
        assert_eq!(p.nodes.len(), 1, "failed for header: {hdr:?}, got:\n{app}");
        assert_eq!(p.nodes[0].name, "x");
    }
}

#[test]
fn test_format_yaml_scalar_pipes_hex_and_control_chars() {
    for val in ["|leading", ">fold", "0x1234", "0o755", "esc\x1b[31m"] {
        let mut node = sample_node("edge");
        node.pass = val.to_string();
        let yaml = append_node_preserving_comments("nodes:\n", &node);
        let parsed = parse_config_str(&yaml).unwrap();
        assert_eq!(parsed.nodes[0].pass, val, "roundtrip failed for {val:?}");
    }
}

#[test]
fn test_forwards_yaml_roundtrip_and_validation() {
    use ssh_manager::config::model::validate_config;

    let mut node = sample_node("tun");
    node.jump = None;
    node.forwards = vec![
        "L:8080:127.0.0.1:80".to_string(),
        "D:1080".to_string(),
        "R:9000:127.0.0.1:3000".to_string(),
    ];
    let yaml = append_node_preserving_comments("nodes:\n", &node);
    assert!(yaml.contains("forwards:"), "yaml:\n{yaml}");
    let parsed = parse_config_str(&yaml).unwrap();
    assert_eq!(parsed.nodes[0].forwards, node.forwards);
    assert!(validate_config(&parsed).is_ok());

    let bad = "nodes:\n  - name: badtun\n    host: 10.0.0.1\n    forwards:\n      - Z:1234\n";
    let bad_cfg = parse_config_str(bad).unwrap();
    assert!(validate_config(&bad_cfg).is_err());
}

#[test]
fn test_inline_comment_parsing_ignores_hashes_inside_quotes() {
    use ssh_manager::config::writer::set_top_level_scalar_preserving_comments;

    for original in [
        "lang: \"en # not-a-comment\" # real comment\nnodes:\n",
        "lang: 'en # not-a-comment' # real comment\nnodes:\n",
    ] {
        let updated = set_top_level_scalar_preserving_comments(original, "lang", "zh-CN");
        let parsed = parse_config_str(&updated).unwrap();
        assert_eq!(parsed.lang.as_deref(), Some("zh-CN"));
        assert!(updated.contains("# real comment"), "updated:\n{updated}");
        assert!(!updated.contains("not-a-comment"), "updated:\n{updated}");
    }

    let header = "nodes: [] # keep # header\n";
    let appended = append_node_preserving_comments(header, &sample_node("n1"));
    assert!(
        appended.contains("# keep # header"),
        "appended:\n{appended}"
    );
    let parsed = parse_config_str(&appended).unwrap();
    assert_eq!(parsed.nodes.len(), 1);
}

#[test]
fn test_delete_node_preserves_blank_lines_outside_deleted_block() {
    let original = "\
# Header paragraph


nodes:
  - name: n1
    host: 1.1.1.1
  - name: n2
    host: 2.2.2.2

# Footer paragraph


# End
";
    let updated = delete_node_preserving_comments(original, 2).unwrap();
    assert!(
        updated.contains("# Header paragraph\n\n\nnodes:"),
        "unrelated blank lines changed:\n{updated}"
    );
    assert!(
        updated.contains("# Footer paragraph\n\n\n# End"),
        "unrelated blank lines changed:\n{updated}"
    );
    let parsed = parse_config_str(&updated).unwrap();
    assert_eq!(parsed.nodes.len(), 1);
    assert_eq!(parsed.nodes[0].name, "n1");
}
