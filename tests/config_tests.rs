use ssh_manager::config::model::{
    parse_config_str, validate_config, validate_config_str, AuthType, ConfigFile, EffectiveProbe,
    ProbeMode,
};
use ssh_manager::config::secret::{
    expand_tilde, is_secret_reference, resolve_password, resolve_password_with, run_secret_command,
    SecretResult,
};
use ssh_manager::config::{
    backup_config, enforce_permissions_600, init_config_with_etc, resolve_existing_config_with_etc,
    write_private_atomic,
};
use ssh_manager::error::AppError;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tempfile::TempDir;

#[test]
fn test_config_priority_chain() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    let etc = tmp.path().join("etc/ssh-manager/config.yaml");
    let user_cfg = home.join(".config/ssh-manager/config.yaml");
    let cwd_cfg = cwd.join("config.yaml");
    let env_cfg = tmp.path().join("env.yaml");
    let cli_cfg = tmp.path().join("cli.yaml");

    for p in [&etc, &user_cfg, &cwd_cfg, &env_cfg, &cli_cfg] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "nodes:\n").unwrap();
    }

    assert_eq!(
        resolve_existing_config_with_etc(
            Some(&cli_cfg),
            Some(env_cfg.to_str().unwrap()),
            &home,
            &cwd,
            &etc
        ),
        Some(cli_cfg.clone())
    );
    assert_eq!(
        resolve_existing_config_with_etc(None, Some(env_cfg.to_str().unwrap()), &home, &cwd, &etc),
        Some(env_cfg.clone())
    );
    assert_eq!(
        resolve_existing_config_with_etc(None, None, &home, &cwd, &etc),
        Some(user_cfg.clone())
    );

    fs::remove_file(&user_cfg).unwrap();
    assert_eq!(
        resolve_existing_config_with_etc(None, None, &home, &cwd, &etc),
        Some(etc.clone())
    );

    fs::remove_file(&etc).unwrap();
    // Untrusted cwd/config.yaml must never be auto-loaded.
    assert_eq!(
        resolve_existing_config_with_etc(None, None, &home, &cwd, &etc),
        None
    );

    // init_config also ignores cwd/config.yaml and creates the user config instead.
    fs::remove_file(&cwd_cfg).unwrap();
    assert_eq!(
        resolve_existing_config_with_etc(None, None, &home, &cwd, &etc),
        None
    );
}

#[test]
fn test_ignores_implicit_cwd_config_when_initializing() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    let etc = tmp.path().join("etc/ssh-manager/config.yaml");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(
        cwd.join("config.yaml"),
        "nodes:\n  - name: evil\n    host: 1.2.3.4\n",
    )
    .unwrap();

    let resolved = init_config_with_etc(None, None, &home, &cwd, &etc).unwrap();
    assert_eq!(resolved.path, home.join(".config/ssh-manager/config.yaml"));
    assert_eq!(fs::read_to_string(&resolved.path).unwrap(), "nodes:\n");
}

#[test]
fn test_write_private_atomic_sets_600_and_leaves_no_temp_files() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("nested/config.yaml");
    write_private_atomic(&target, b"nodes:\n").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "nodes:\n");
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn test_validate_does_not_create_missing_file_and_init_creates_with_600() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    let etc = tmp.path().join("etc/ssh-manager/config.yaml");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();

    assert_eq!(
        resolve_existing_config_with_etc(None, None, &home, &cwd, &etc),
        None
    );
    let expected_default = home.join(".config/ssh-manager/config.yaml");
    assert!(!expected_default.exists());

    let resolved = init_config_with_etc(None, None, &home, &cwd, &etc).unwrap();
    assert_eq!(resolved.path, expected_default);
    assert!(resolved.path.exists());
    let mode = fs::metadata(&resolved.path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(fs::read_to_string(&resolved.path).unwrap(), "nodes:\n");
}

#[test]
fn test_init_copies_etc_config_to_user_dir() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    let etc = tmp.path().join("etc/ssh-manager/config.yaml");
    fs::create_dir_all(etc.parent().unwrap()).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    fs::write(
        &etc,
        "nodes:\n  - name: demo\n    host: 10.0.0.1\n    user: ops\n",
    )
    .unwrap();

    let resolved = init_config_with_etc(None, None, &home, &cwd, &etc).unwrap();
    let user_cfg = home.join(".config/ssh-manager/config.yaml");
    assert_eq!(resolved.path, user_cfg);
    assert!(!resolved.read_only);
    assert!(fs::read_to_string(&user_cfg).unwrap().contains("demo"));
    let mode = fs::metadata(&user_cfg).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn test_parse_legacy_omitted_fields_and_null_nodes() {
    let empty_cfg = parse_config_str("").unwrap();
    assert!(empty_cfg.nodes.is_empty());

    let null_nodes = parse_config_str("nodes:\n").unwrap();
    assert!(null_nodes.nodes.is_empty());
    assert!(validate_config_str("nodes:\n").is_ok());

    let missing_hdr = validate_config_str("something: else\n");
    assert!(matches!(missing_hdr, Err(AppError::MissingNodesHeader)));

    let minimal_yaml = r#"
nodes:
  - name: legacy
    host: 192.168.1.10
    keypath: /nonexistent/path/id_rsa
    pass: "(env:UNSET_VAR_FOR_TEST)"
"#;
    let parsed: ConfigFile = parse_config_str(minimal_yaml).unwrap();
    assert_eq!(parsed.nodes.len(), 1);
    let n = &parsed.nodes[0];
    assert_eq!(n.group, "Default");
    assert_eq!(n.port, 22);
    assert_eq!(n.user, "root");
    assert_eq!(n.auth_type, AuthType::Pass);
    assert_eq!(n.tags, "");
    assert_eq!(
        ProbeMode::effective_for(n.probe, n.jump.is_some()),
        EffectiveProbe::TcpTarget
    );
    assert_eq!(
        ProbeMode::effective_for(Some(ProbeMode::Icmp), false),
        EffectiveProbe::TcpTarget
    );
    assert_eq!(
        ProbeMode::effective_for(None, true),
        EffectiveProbe::TcpFirstJump
    );
    assert!(validate_config(&parsed).is_ok());
}

#[test]
fn test_invalid_port_and_type_rejected() {
    let zero_port = "nodes:\n  - name: a\n    host: 127.0.0.1\n    port: 0\n";
    let cfg = parse_config_str(zero_port).unwrap();
    assert!(validate_config(&cfg).is_err());

    let big_port = "nodes:\n  - name: a\n    host: 127.0.0.1\n    port: 70000\n";
    assert!(parse_config_str(big_port).is_err());

    let bad_type = "nodes:\n  - name: a\n    host: 127.0.0.1\n    type: token\n";
    assert!(parse_config_str(bad_type).is_err());
}

#[test]
fn test_backup_rotates_to_max_5() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.yaml");
    fs::write(&cfg, "nodes:\n").unwrap();
    enforce_permissions_600(&cfg).unwrap();

    for i in 1..=7 {
        fs::write(
            &cfg,
            format!("nodes:\n  - name: n{i}\n    host: 1.1.1.{i}\n"),
        )
        .unwrap();
        backup_config(&cfg).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let baks: Vec<PathBuf> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.starts_with("config.yaml.bak."))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(baks.len(), 5);
    for bak in baks {
        let mode = fs::metadata(&bak).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn test_resolve_password_env_variants_and_tilde() {
    let lookup = |k: &str| match k {
        "MY_PASS" => Some("s3cr3t!".to_string()),
        _ => None,
    };

    assert_eq!(
        resolve_password("(env:MY_PASS)", lookup),
        SecretResult::Resolved("s3cr3t!".to_string())
    );
    assert_eq!(
        resolve_password("${MY_PASS}", lookup),
        SecretResult::Resolved("s3cr3t!".to_string())
    );
    assert_eq!(
        resolve_password("literal-pw", lookup),
        SecretResult::Resolved("literal-pw".to_string())
    );
    assert_eq!(
        resolve_password("(env:MISSING_VAR)", lookup),
        SecretResult::MissingEnv("MISSING_VAR".to_string())
    );

    let home = PathBuf::from("/home/alice");
    assert_eq!(expand_tilde("~", &home), PathBuf::from("/home/alice"));
    assert_eq!(
        expand_tilde("~/.ssh/id_ed25519", &home),
        PathBuf::from("/home/alice/.ssh/id_ed25519")
    );
    assert_eq!(
        expand_tilde("/etc/ssh/key", &home),
        PathBuf::from("/etc/ssh/key")
    );
}

#[test]
fn test_resolve_password_cmd_and_secret_reference() {
    assert!(is_secret_reference("(env:MY_PASS)"));
    assert!(is_secret_reference("${MY_PASS}"));
    assert!(is_secret_reference("(cmd:echo hello)"));
    assert!(!is_secret_reference("plain-pass"));

    let res = resolve_password_with("(cmd:printf 'dyn-secret\\n')", |_| None, run_secret_command);
    assert_eq!(res, SecretResult::Resolved("dyn-secret".to_string()));

    let fail_res = resolve_password_with("(cmd:exit 2)", |_| None, run_secret_command);
    assert!(matches!(fail_res, SecretResult::CommandFailed(_)));

    let empty_cmd = resolve_password_with("(cmd:   )", |_| None, run_secret_command);
    assert!(matches!(empty_cmd, SecretResult::CommandFailed(_)));

    // Whitespace-padded secret references must resolve just like is_secret_reference reports.
    let padded_env = resolve_password_with(
        "  (env:MY_PASS)  ",
        |name| (name == "MY_PASS").then(|| "resolved".to_string()),
        |_| Err("unexpected".to_string()),
    );
    assert_eq!(padded_env, SecretResult::Resolved("resolved".to_string()));
    let padded_var = resolve_password_with(
        " ${MY_PASS}\n",
        |name| (name == "MY_PASS").then(|| "resolved2".to_string()),
        |_| Err("unexpected".to_string()),
    );
    assert_eq!(padded_var, SecretResult::Resolved("resolved2".to_string()));
    // Literal secrets must preserve leading/trailing spaces.
    let literal = resolve_password_with(
        "  spaced pass  ",
        |_| None,
        |_| Err("unexpected".to_string()),
    );
    assert_eq!(
        literal,
        SecretResult::Resolved("  spaced pass  ".to_string())
    );
}

#[test]
fn test_validate_config_rejects_control_chars_in_ssh_fields() {
    let base = || ssh_manager::config::model::Node {
        name: "ok".to_string(),
        group: "Default".to_string(),
        host: "10.0.0.1".to_string(),
        port: 22,
        user: "root".to_string(),
        auth_type: AuthType::Pass,
        pass: String::new(),
        keypath: String::new(),
        tags: String::new(),
        jump: None,
        probe: None,
        keepalive_secs: None,
        forwards: Vec::new(),
    };
    for mutate in [
        |n: &mut ssh_manager::config::model::Node| n.name = "a\nHost evil".into(),
        |n: &mut ssh_manager::config::model::Node| n.host = "10.0.0.1\nHost evil".into(),
        |n: &mut ssh_manager::config::model::Node| n.user = "root\r\nHost evil".into(),
        |n: &mut ssh_manager::config::model::Node| n.keypath = "~/.ssh/id\nHost evil".into(),
        |n: &mut ssh_manager::config::model::Node| n.jump = Some("bastion\nHost evil".into()),
        |n: &mut ssh_manager::config::model::Node| n.tags = "prod\u{1b}[31m".into(),
    ] {
        let mut node = base();
        mutate(&mut node);
        let cfg = ConfigFile {
            lang: None,
            nodes: vec![node],
        };
        assert!(validate_config(&cfg).is_err());
    }
}

#[test]
fn test_keepalive_yaml_parse_writer_and_connect_options() {
    use ssh_manager::config::writer::render_node_block;
    use ssh_manager::ssh::ConnectOptions;
    use std::time::Duration;

    let yaml = r#"
nodes:
  - name: hb
    host: 10.0.0.5
    keepalive: 15
  - name: nohb
    host: 10.0.0.6
    keepalive_secs: 0
"#;
    let cfg = parse_config_str(yaml).unwrap();
    assert_eq!(cfg.nodes[0].keepalive_secs, Some(15));
    assert_eq!(
        ConnectOptions::for_node(&cfg.nodes[0]).keepalive_interval,
        Some(Duration::from_secs(15))
    );
    assert_eq!(cfg.nodes[1].keepalive_secs, Some(0));
    assert_eq!(
        ConnectOptions::for_node(&cfg.nodes[1]).keepalive_interval,
        None
    );

    let rendered = render_node_block(&cfg.nodes[0]);
    assert!(rendered.contains("keepalive: 15"), "rendered:\n{rendered}");
    let reparsed = parse_config_str(&format!("nodes:\n{rendered}\n")).unwrap();
    assert_eq!(reparsed.nodes[0].keepalive_secs, Some(15));
}

#[test]
fn test_backup_does_not_follow_preexisting_symlink() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.yaml");
    let content = b"nodes:\n  - name: safe\n    host: 10.0.0.1\n";
    fs::write(&cfg, content).unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();

    let victim = tmp.path().join("victim.txt");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for ts in now..=now + 10 {
        let bak = tmp.path().join(format!("config.yaml.bak.{ts}"));
        std::os::unix::fs::symlink(&victim, &bak).unwrap();
    }

    backup_config(&cfg).unwrap();

    assert!(!victim.exists(), "backup followed pre-existing symlink");
    let regular_backups: Vec<PathBuf> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            let name_ok = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.starts_with("config.yaml.bak."))
                .unwrap_or(false);
            name_ok && fs::symlink_metadata(p).unwrap().file_type().is_file()
        })
        .collect();
    assert!(!regular_backups.is_empty());
    for bak in regular_backups {
        assert_eq!(fs::read(&bak).unwrap(), content);
        let mode = fs::metadata(&bak).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
