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
