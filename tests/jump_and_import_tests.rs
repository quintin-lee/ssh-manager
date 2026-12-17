use ssh_manager::config::model::{parse_config_str, validate_config, AuthType, ConfigFile, Node};
use ssh_manager::import_export::{
    decode_config_base64, encode_config_base64, export_ssh_config_str, import_ssh_config_from_path,
    import_ssh_config_str, redact_config_passwords_str,
};
use ssh_manager::ssh::jump::{parse_jump_list, resolve_jump_chain, validate_jump_graph, JumpSpec};
use ssh_manager::ssh::{
    parse_dynamic_forward, parse_local_forward, parse_remote_forward, parse_tunnel_rule, TunnelRule,
};

fn init_i18n() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = ssh_manager::i18n::I18n::init("en-US");
    });
}

fn mk_node(name: &str, host: &str, jump: Option<&str>) -> Node {
    Node {
        name: name.to_string(),
        group: "Default".to_string(),
        host: host.to_string(),
        port: 22,
        user: "root".to_string(),
        auth_type: AuthType::Pass,
        pass: String::new(),
        keypath: String::new(),
        tags: String::new(),
        jump: jump.map(str::to_string),
        probe: None,
        keepalive_secs: None,
        forwards: Vec::new(),
    }
}

#[test]
fn test_jump_spec_bare_string_is_strictly_node_ref() {
    init_i18n();
    assert_eq!(
        parse_jump_list("bastion").unwrap(),
        vec![JumpSpec::NodeRef("bastion".to_string())]
    );
    assert_eq!(
        parse_jump_list("jump.internal").unwrap(),
        vec![JumpSpec::NodeRef("jump.internal".to_string())]
    );

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![mk_node("app", "10.0.0.2", Some("bastion-typo"))],
    };
    assert!(validate_jump_graph(&cfg).is_err());
    assert!(validate_config(&cfg).is_err());
}

#[test]
fn test_jump_spec_inline_formats_including_ipv4_and_ipv6() {
    init_i18n();
    assert_eq!(
        parse_jump_list("ops@10.0.1.1:2222").unwrap(),
        vec![JumpSpec::Inline {
            user: Some("ops".to_string()),
            host: "10.0.1.1".to_string(),
            port: 2222,
        }]
    );
    assert_eq!(
        parse_jump_list("10.0.1.1").unwrap(),
        vec![JumpSpec::Inline {
            user: None,
            host: "10.0.1.1".to_string(),
            port: 22,
        }]
    );
    assert_eq!(
        parse_jump_list("[::1]:2222").unwrap(),
        vec![JumpSpec::Inline {
            user: None,
            host: "::1".to_string(),
            port: 2222,
        }]
    );
    assert_eq!(
        parse_jump_list("ops@[2001:db8::1]").unwrap(),
        vec![JumpSpec::Inline {
            user: Some("ops".to_string()),
            host: "2001:db8::1".to_string(),
            port: 22,
        }]
    );
}

#[test]
fn test_jump_cycle_detection_and_duplicate_name_ambiguity() {
    init_i18n();
    let self_loop = ConfigFile {
        lang: None,
        nodes: vec![mk_node("A", "10.0.0.1", Some("A"))],
    };
    assert!(validate_jump_graph(&self_loop).is_err());

    let two_cycle = ConfigFile {
        lang: None,
        nodes: vec![
            mk_node("A", "10.0.0.1", Some("B")),
            mk_node("B", "10.0.0.2", Some("A")),
        ],
    };
    assert!(validate_jump_graph(&two_cycle).is_err());

    let dup_unused = ConfigFile {
        lang: None,
        nodes: vec![
            mk_node("dup", "10.0.0.1", None),
            mk_node("dup", "10.0.0.2", None),
        ],
    };
    assert!(validate_jump_graph(&dup_unused).is_ok());

    let dup_used = ConfigFile {
        lang: None,
        nodes: vec![
            mk_node("dup", "10.0.0.1", None),
            mk_node("dup", "10.0.0.2", None),
            mk_node("app", "10.0.0.3", Some("dup")),
        ],
    };
    assert!(validate_jump_graph(&dup_used).is_err());

    let valid_chain = ConfigFile {
        lang: None,
        nodes: vec![
            mk_node("j0", "10.0.0.1", None),
            mk_node("j1", "10.0.0.2", Some("j0")),
            mk_node("app", "10.0.0.3", Some("j1,ops@10.0.0.4:2200")),
        ],
    };
    assert!(validate_jump_graph(&valid_chain).is_ok());
    let hops = resolve_jump_chain(&valid_chain, &valid_chain.nodes[2]).unwrap();
    let hop_hosts: Vec<&str> = hops.iter().map(|h| h.host.as_str()).collect();
    assert_eq!(hop_hosts, vec!["10.0.0.1", "10.0.0.2", "10.0.0.4"]);
}

#[test]
fn test_import_ssh_config_inherits_host_star_and_proxyjump() {
    init_i18n();
    let existing = parse_config_str("nodes:\n  - name: existing\n    host: 10.0.0.1\n").unwrap();
    let ssh_cfg = "\
Host *
    User ops
    Port 2200
    ProxyJump bastion

Host existing
    HostName 10.0.0.1

Host fresh
    HostName 10.0.0.2
    IdentityFile \"~/.ssh/id_fresh\"

Host direct
    HostName 10.0.0.3
    Port 22
    User alice
    ProxyJump none
";
    let (imported, skipped) = import_ssh_config_str(ssh_cfg, &existing);
    assert_eq!(skipped, 1);
    assert_eq!(imported.len(), 2);
    assert_eq!(imported[0].name, "fresh");
    assert_eq!(imported[0].user, "ops");
    assert_eq!(imported[0].port, 2200);
    assert_eq!(imported[0].auth_type, AuthType::Key);
    assert_eq!(imported[0].keypath, "~/.ssh/id_fresh");
    assert_eq!(imported[0].jump.as_deref(), Some("bastion"));

    assert_eq!(imported[1].name, "direct");
    assert_eq!(imported[1].port, 22);
    assert_eq!(imported[1].user, "alice");
    assert_eq!(imported[1].jump, None);

    let exported = export_ssh_config_str(&ConfigFile {
        lang: None,
        nodes: imported,
    });
    assert!(exported.contains("Host fresh"));
    assert!(exported.contains("IdentityFile ~/.ssh/id_fresh"));
    assert!(exported.contains("ProxyJump bastion"));
    assert!(exported.contains("# Group: Imported"));
}

#[test]
fn test_base64_roundtrip_and_invalid_input() {
    init_i18n();
    let raw = "nodes:\n  - name: test\n    pass: \"p@ss!with#special\"\n";
    let encoded = encode_config_base64(raw);
    let decoded = decode_config_base64(&format!("  {encoded}\n")).unwrap();
    assert_eq!(decoded, raw);
    assert!(decode_config_base64("not valid base64!!!").is_err());
}

#[test]
fn test_import_ssh_config_multi_alias_omitted_hostname_and_include() {
    init_i18n();
    let tmp = tempfile::TempDir::new().unwrap();
    let ssh_dir = tmp.path().join(".ssh");
    let conf_d = ssh_dir.join("conf.d");
    std::fs::create_dir_all(&conf_d).unwrap();

    std::fs::write(
        ssh_dir.join("config"),
        "\
Include conf.d/*.conf
Include missing/*.conf

Host web1 web2
    HostName 10.0.1.10
    User deploy

Host app.internal *.ignored !excluded
    Port 2222
",
    )
    .unwrap();

    // Mutual Include cycle between a.conf -> b.conf -> ../config should safely terminate
    std::fs::write(
        conf_d.join("a.conf"),
        "\
Include b.conf
Host edge
    HostName 192.0.2.1
",
    )
    .unwrap();
    std::fs::write(
        conf_d.join("b.conf"),
        "\
Include a.conf
Include ../config
Host db-alias
    User postgres
",
    )
    .unwrap();

    let existing = ConfigFile {
        lang: None,
        nodes: Vec::new(),
    };
    let (imported, skipped) =
        import_ssh_config_from_path(&ssh_dir.join("config"), &existing, tmp.path()).unwrap();
    assert_eq!(skipped, 0);
    let summary: Vec<(&str, &str, &str, u16)> = imported
        .iter()
        .map(|n| (n.name.as_str(), n.host.as_str(), n.user.as_str(), n.port))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("db-alias", "db-alias", "postgres", 22),
            ("edge", "192.0.2.1", "root", 22),
            ("web1", "10.0.1.10", "deploy", 22),
            ("web2", "10.0.1.10", "deploy", 22),
            ("app.internal", "app.internal", "root", 2222),
        ]
    );
}

#[test]
fn test_redact_config_passwords_preserves_env_and_masks_plaintext() {
    init_i18n();
    let mut n1 = mk_node("plain", "10.0.0.1", None);
    n1.pass = "My$ecret!".to_string();
    let mut n2 = mk_node("env1", "10.0.0.2", None);
    n2.pass = "(env:PROD_PASS)".to_string();
    let mut n3 = mk_node("env2", "10.0.0.3", None);
    n3.pass = "${STAGE_PASS}".to_string();
    let mut n4 = mk_node("cmdnode", "10.0.0.4", None);
    n4.pass = "(cmd:pass show prod/ssh)".to_string();
    let n5 = mk_node("keynode", "10.0.0.5", None);

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1, n2, n3, n4, n5],
    };
    let redacted = redact_config_passwords_str(&cfg);
    assert!(!redacted.contains("My$ecret!"));
    assert!(redacted.contains("***REDACTED***"));
    assert!(redacted.contains("(env:PROD_PASS)"));
    assert!(redacted.contains("${STAGE_PASS}"));
    assert!(redacted.contains("(cmd:pass show prod/ssh)"));

    let parsed = parse_config_str(&redacted).unwrap();
    assert_eq!(parsed.nodes[0].pass, "***REDACTED***");
    assert_eq!(parsed.nodes[1].pass, "(env:PROD_PASS)");
    assert_eq!(parsed.nodes[2].pass, "${STAGE_PASS}");
    assert_eq!(parsed.nodes[3].pass, "(cmd:pass show prod/ssh)");
    assert_eq!(parsed.nodes[4].pass, "");
}

#[test]
fn test_forward_spec_parsing_ipv4_ipv6_and_errors() {
    init_i18n();
    let f1 = parse_local_forward("8080:127.0.0.1:80").unwrap();
    assert_eq!(f1.bind_addr, "127.0.0.1");
    assert_eq!(f1.bind_port, 8080);
    assert_eq!(f1.target_host, "127.0.0.1");
    assert_eq!(f1.target_port, 80);

    let f2 = parse_local_forward("[::1]:9090:[2001:db8::1]:5432").unwrap();
    assert_eq!(f2.bind_addr, "::1");
    assert_eq!(f2.bind_port, 9090);
    assert_eq!(f2.target_host, "2001:db8::1");
    assert_eq!(f2.target_port, 5432);

    let d1 = parse_dynamic_forward("1080").unwrap();
    assert_eq!(d1.bind_addr, "127.0.0.1");
    assert_eq!(d1.bind_port, 1080);

    let d2 = parse_dynamic_forward("[::1]:1080").unwrap();
    assert_eq!(d2.bind_addr, "::1");
    assert_eq!(d2.bind_port, 1080);

    assert!(parse_local_forward("bad").is_err());
    assert!(parse_local_forward("8080:host:0").is_err());
    assert!(parse_dynamic_forward("0.0.0.0:notaport").is_err());

    let r1 = parse_remote_forward("9000:127.0.0.1:3000").unwrap();
    assert_eq!(r1.bind_addr, "127.0.0.1");
    assert_eq!(r1.bind_port, 9000);
    assert_eq!(r1.target_host, "127.0.0.1");
    assert_eq!(r1.target_port, 3000);

    let r2 = parse_remote_forward("[::1]:0:[2001:db8::2]:8080").unwrap();
    assert_eq!(r2.bind_addr, "::1");
    assert_eq!(r2.bind_port, 0);
    assert_eq!(r2.target_host, "2001:db8::2");
    assert_eq!(r2.target_port, 8080);

    assert!(parse_remote_forward("9000:127.0.0.1:0").is_err());
    assert!(parse_remote_forward("bad").is_err());

    assert!(matches!(
        parse_tunnel_rule("L:8080:127.0.0.1:80").unwrap(),
        TunnelRule::Local(_)
    ));
    assert!(matches!(
        parse_tunnel_rule("-D 1080").unwrap(),
        TunnelRule::Dynamic(_)
    ));
    let r_rule = parse_tunnel_rule("R:9000:127.0.0.1:3000").unwrap();
    assert!(matches!(r_rule, TunnelRule::Remote(_)));
    assert_eq!(r_rule.to_config_string(), "R:127.0.0.1:9000:127.0.0.1:3000");
    assert!(parse_tunnel_rule("X:80:127.0.0.1:80").is_err());
}

#[test]
fn test_export_ssh_config_sanitizes_control_characters() {
    init_i18n();
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![Node {
            name: "prod\nHost injected".to_string(),
            group: "Grp\nHost injected2".to_string(),
            host: "10.0.0.1\r\n  ProxyCommand evil".to_string(),
            port: 22,
            user: "alice\n  IdentityFile /tmp/evil".to_string(),
            auth_type: AuthType::Key,
            pass: String::new(),
            keypath: "~/.ssh/id\nHost injected3".to_string(),
            tags: String::new(),
            jump: Some("bastion\nHost injected4".to_string()),
            probe: None,
            keepalive_secs: None,
            forwards: Vec::new(),
        }],
    };
    let exported = export_ssh_config_str(&cfg);
    for line in exported.lines() {
        let trimmed = line.trim_start();
        assert!(
            !trimmed.starts_with("Host injected")
                && !trimmed.starts_with("ProxyCommand evil")
                && !trimmed.starts_with("IdentityFile /tmp/evil"),
            "unexpected injected line: {line:?}\n{exported}"
        );
    }
}

#[test]
fn test_import_ssh_config_applies_global_directives_before_first_host() {
    init_i18n();
    let existing = ConfigFile {
        lang: None,
        nodes: Vec::new(),
    };
    let ssh_cfg = "\
# Global defaults before the first Host block
User ops
Port 2201
IdentityFile \"~/.ssh/global_key\"
ProxyJump bastion

Host web
    HostName 10.0.0.10

Host override
    HostName 10.0.0.11
    User root
    Port 22
    IdentityFile \"~/.ssh/custom\"
    ProxyJump none
";
    let (imported, skipped) = import_ssh_config_str(ssh_cfg, &existing);
    assert_eq!(skipped, 0);
    assert_eq!(imported.len(), 2);

    let web = &imported[0];
    assert_eq!(web.name, "web");
    assert_eq!(web.host, "10.0.0.10");
    assert_eq!(web.user, "ops");
    assert_eq!(web.port, 2201);
    assert_eq!(web.auth_type, AuthType::Key);
    assert_eq!(web.keypath, "~/.ssh/global_key");
    assert_eq!(web.jump.as_deref(), Some("bastion"));

    let over = &imported[1];
    assert_eq!(over.name, "override");
    assert_eq!(over.user, "root");
    assert_eq!(over.port, 22);
    assert_eq!(over.keypath, "~/.ssh/custom");
    assert_eq!(over.jump, None);
}

#[test]
fn test_import_ssh_config_keeps_hashes_inside_quoted_values() {
    init_i18n();
    let existing = ConfigFile {
        lang: None,
        nodes: Vec::new(),
    };
    let ssh_cfg = "\
Host hashy
    HostName 10.0.0.9 # server comment
    User \"ops#team\" # trailing comment
    IdentityFile \"/tmp/key#1\"
    ProxyJump \"jump#2\" # another comment
";
    let (imported, skipped) = import_ssh_config_str(ssh_cfg, &existing);
    assert_eq!(skipped, 0);
    assert_eq!(imported.len(), 1);
    let node = &imported[0];
    assert_eq!(node.host, "10.0.0.9");
    assert_eq!(node.user, "ops#team");
    assert_eq!(node.keypath, "/tmp/key#1");
    assert_eq!(node.jump.as_deref(), Some("jump#2"));
}
