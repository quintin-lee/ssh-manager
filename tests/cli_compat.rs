use clap::Parser;
use ssh_manager::cli::CliArgs;
use ssh_manager::history::{load_recent_connections, record_connection};
use std::fs;
use std::process::Command;
use tempfile::TempDir;

fn sshm_bin() -> &'static str {
    env!("CARGO_BIN_EXE_sshm")
}

#[test]
fn test_version_help_and_error_exit_codes() {
    let ver_file = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/VERSION"))
        .unwrap()
        .trim()
        .to_string();

    let out = Command::new(sshm_bin()).arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("SSH Manager v{ver_file}")
    );

    let out_v = Command::new(sshm_bin()).arg("-v").output().unwrap();
    assert_eq!(out_v.status.code(), Some(0));

    let out_h = Command::new(sshm_bin()).arg("--help").output().unwrap();
    assert_eq!(out_h.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out_h.stdout).contains("SSH Manager"));

    let out_short_h = Command::new(sshm_bin()).arg("-h").output().unwrap();
    assert_eq!(out_short_h.status.code(), Some(0));

    let out_unknown = Command::new(sshm_bin()).arg("--unknown").output().unwrap();
    assert_eq!(out_unknown.status.code(), Some(1));

    let out_missing_cfg = Command::new(sshm_bin()).arg("--config").output().unwrap();
    assert_eq!(out_missing_cfg.status.code(), Some(1));
}

#[test]
fn test_list_json_and_text_flag_order() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.yaml");
    fs::write(
        &cfg,
        r#"nodes:
  - name: 'web:"1"\a'
    group: "Grp:1"
    host: 10.0.0.1
    port: 22
    user: root
    type: pass
    pass: "secret"
    keypath: ""
    tags: 't"1'
  - name: app-via-jump
    group: Prod
    host: 10.0.0.2
    port: 2222
    user: ops
    type: key
    keypath: ~/.ssh/id_ed25519
    jump: 'web:"1"\a'
"#,
    )
    .unwrap();

    let out = Command::new(sshm_bin())
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--format",
            "json",
            "--list",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let arr = parsed.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["name"], "web:\"1\"\\a");
    assert_eq!(arr[1]["jump"], "web:\"1\"\\a");
    assert!(!stdout.contains("secret"));

    let out_txt = Command::new(sshm_bin())
        .args(["--config", cfg.to_str().unwrap(), "--list"])
        .output()
        .unwrap();
    assert_eq!(out_txt.status.code(), Some(0));
    let txt = String::from_utf8_lossy(&out_txt.stdout);
    assert!(txt.contains("[1] web:\"1\"\\a (10.0.0.1:22) [Grp:1] [pass]"));
    assert!(txt.contains("[2] app-via-jump (10.0.0.2:2222) [Prod] [key]"));

    let out_bad_fmt = Command::new(sshm_bin())
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--list",
            "--format",
            "xml",
        ])
        .output()
        .unwrap();
    assert_eq!(out_bad_fmt.status.code(), Some(1));
}

#[test]
fn test_validate_behavior_and_messages() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("missing.yaml");
    let out_missing = Command::new(sshm_bin())
        .env("SSH_MANAGER_CONFIG", missing.to_str().unwrap())
        .arg("--validate")
        .output()
        .unwrap();
    assert_eq!(out_missing.status.code(), Some(1));
    assert!(!missing.exists());
    let msg_missing = format!(
        "{}{}",
        String::from_utf8_lossy(&out_missing.stdout),
        String::from_utf8_lossy(&out_missing.stderr)
    );
    assert!(msg_missing.contains("Config file not found"));

    let no_hdr = tmp.path().join("no_hdr.yaml");
    fs::write(&no_hdr, "something: else\n").unwrap();
    let out_no_hdr = Command::new(sshm_bin())
        .args(["--config", no_hdr.to_str().unwrap(), "--validate"])
        .output()
        .unwrap();
    assert_eq!(out_no_hdr.status.code(), Some(1));
    let msg_no_hdr = format!(
        "{}{}",
        String::from_utf8_lossy(&out_no_hdr.stdout),
        String::from_utf8_lossy(&out_no_hdr.stderr)
    );
    assert!(msg_no_hdr.contains("Config missing nodes: header"));

    let cyclic = tmp.path().join("cyclic.yaml");
    fs::write(
        &cyclic,
        "nodes:\n  - name: a\n    host: 1.1.1.1\n    jump: b\n  - name: b\n    host: 2.2.2.2\n    jump: a\n",
    )
    .unwrap();
    let out_cyclic = Command::new(sshm_bin())
        .args(["--config", cyclic.to_str().unwrap(), "--validate"])
        .output()
        .unwrap();
    assert_eq!(out_cyclic.status.code(), Some(1));

    let valid = tmp.path().join("valid.yaml");
    fs::write(
        &valid,
        "nodes:\n  - name: test\n    host: 127.0.0.1\n    user: root\n",
    )
    .unwrap();
    let out_valid = Command::new(sshm_bin())
        .args(["--config", valid.to_str().unwrap(), "--validate"])
        .output()
        .unwrap();
    assert_eq!(out_valid.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out_valid.stdout).contains("Config valid: 1 nodes"));
}

#[test]
fn test_cli_import_export_preserves_comments() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.yaml");
    let ssh_cfg = tmp.path().join("ssh_config");
    fs::write(
        &cfg,
        "# Keep this comment\nnodes:\n  - name: existing\n    host: 10.0.0.1\n",
    )
    .unwrap();
    fs::write(
        &ssh_cfg,
        "Host existing\n    HostName 10.0.0.1\n\nHost demo\n    HostName 10.0.0.2\n    User alice\n    ProxyJump existing\n",
    )
    .unwrap();

    let out_imp = Command::new(sshm_bin())
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--import-ssh-config",
            ssh_cfg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_imp.status.code(), Some(0));
    let raw = fs::read_to_string(&cfg).unwrap();
    assert!(raw.contains("# Keep this comment"));
    assert!(raw.contains("demo"));

    let out_exp = Command::new(sshm_bin())
        .args(["--config", cfg.to_str().unwrap(), "--export-ssh-config"])
        .output()
        .unwrap();
    assert_eq!(out_exp.status.code(), Some(0));
    let exp = String::from_utf8_lossy(&out_exp.stdout);
    assert!(exp.contains("Host demo"));
    assert!(exp.contains("ProxyJump existing"));
}

#[test]
fn test_cli_keyword_zero_and_multi_match() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.yaml");
    fs::write(
        &cfg,
        "nodes:\n  - name: prod-web\n    host: 10.0.0.1\n  - name: prod-db\n    host: 10.0.0.2\n",
    )
    .unwrap();

    let out_zero = Command::new(sshm_bin())
        .args(["--config", cfg.to_str().unwrap(), "nonexistent"])
        .output()
        .unwrap();
    assert_eq!(out_zero.status.code(), Some(1));

    let out_multi = Command::new(sshm_bin())
        .args(["--config", cfg.to_str().unwrap(), "prod"])
        .output()
        .unwrap();
    assert_eq!(out_multi.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out_multi.stdout);
    assert!(stdout.contains("prod-web"));
    assert!(stdout.contains("prod-db"));
}

#[test]
fn test_history_deduplication_and_cap_20() {
    let tmp = TempDir::new().unwrap();
    let hist = tmp.path().join("history");

    for i in 1..=25 {
        record_connection(
            &hist,
            &format!("node-{i}"),
            &format!("10.0.0.{i}"),
            1000 + i,
        )
        .unwrap();
    }
    record_connection(&hist, "node-1", "10.0.0.1", 2000).unwrap();

    let raw = fs::read_to_string(&hist).unwrap();
    assert_eq!(raw.lines().count(), 20);
    let recent = load_recent_connections(&hist, 10);
    assert_eq!(recent.len(), 10);
    assert_eq!(recent[0].name, "node-1");
    assert_eq!(recent[0].ts, 2000);
}

#[test]
fn test_history_escapes_pipe_and_newlines_and_loads_legacy() {
    let tmp = TempDir::new().unwrap();
    let hist = tmp.path().join("history");
    record_connection(&hist, "prod|web\n1", "10.0.0.1\nHost evil", 42).unwrap();

    let raw = fs::read_to_string(&hist).unwrap();
    assert_eq!(raw.lines().count(), 1);
    let recent = load_recent_connections(&hist, 5);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].name, "prod|web\n1");
    assert_eq!(recent[0].host, "10.0.0.1\nHost evil");
    assert_eq!(recent[0].ts, 42);
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&hist).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode, 0o600);

    let legacy = tmp.path().join("legacy");
    fs::write(&legacy, "old-node|10.1.1.1|100\n").unwrap();
    let loaded = load_recent_connections(&legacy, 5);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "old-node");
    assert_eq!(loaded[0].ts, 100);
}

#[test]
fn test_cli_remote_exec_args_and_help() {
    let parsed = CliArgs::try_parse_from(["sshm", "prod-web", "--", "ls", "-la", "/var/log"])
        .expect("parse command with flags after --");
    assert_eq!(parsed.keyword.as_deref(), Some("prod-web"));
    assert_eq!(parsed.command, vec!["ls", "-la", "/var/log"]);

    let parsed_par =
        CliArgs::try_parse_from(["sshm", "--parallel", "4", "#web", "--", "uname", "-a"])
            .expect("parse parallel tag exec args");
    assert_eq!(parsed_par.parallel, 4);
    assert_eq!(parsed_par.keyword.as_deref(), Some("#web"));
    assert_eq!(parsed_par.command, vec!["uname", "-a"]);

    let out_h = Command::new(sshm_bin()).arg("--help").output().unwrap();
    assert_eq!(out_h.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&out_h.stdout);
    assert!(help_text.contains("sshm <keyword> -- cmd"));
    assert!(help_text.contains("--parallel"));
    assert!(help_text.contains("-L [bind:]lp:host:hp"));
    assert!(help_text.contains("-D [bind:]port"));

    let parsed_fwd = CliArgs::try_parse_from([
        "sshm",
        "-N",
        "-L",
        "8080:127.0.0.1:80",
        "-D",
        "1080",
        "prod-web",
    ])
    .expect("parse forward flags");
    assert!(parsed_fwd.no_shell);
    assert_eq!(parsed_fwd.local_forwards, vec!["8080:127.0.0.1:80"]);
    assert_eq!(parsed_fwd.dynamic_forwards, vec!["1080"]);
    assert_eq!(parsed_fwd.keyword.as_deref(), Some("prod-web"));

    let out_bad_fwd = Command::new(sshm_bin())
        .args(["-L", "badspec", "prod-web"])
        .output()
        .unwrap();
    assert_eq!(out_bad_fwd.status.code(), Some(1));

    let out_no_kw = Command::new(sshm_bin()).args(["-N"]).output().unwrap();
    assert_eq!(out_no_kw.status.code(), Some(1));

    let parsed_put = CliArgs::try_parse_from(["sshm", "web-1", "--put", "a.txt", "/tmp/a.txt"])
        .expect("parse --put");
    assert_eq!(
        parsed_put.put,
        Some(vec!["a.txt".to_string(), "/tmp/a.txt".to_string()])
    );
    assert!(
        CliArgs::try_parse_from(["sshm", "web-1", "--put", "a", "b", "--get", "c", "d"]).is_err()
    );

    let parsed_rec = CliArgs::try_parse_from(["sshm", "#web", "-r", "--put", "dir", "/tmp/dir"])
        .expect("parse --put -r");
    assert!(parsed_rec.recursive);
    assert_eq!(parsed_rec.keyword.as_deref(), Some("#web"));

    let parsed_sftp = CliArgs::try_parse_from(["sshm", "web-1", "--sftp"]).expect("parse --sftp");
    assert!(parsed_sftp.sftp);
    assert!(CliArgs::try_parse_from(["sshm", "web-1", "--sftp", "--put", "a", "b"]).is_err());

    let out_no_kw_sftp = Command::new(sshm_bin()).args(["--sftp"]).output().unwrap();
    assert_eq!(out_no_kw_sftp.status.code(), Some(1));

    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.yaml");
    fs::write(&cfg, "nodes:\n  - name: web-1\n    host: 127.0.0.1\n").unwrap();
    let out_zero = Command::new(sshm_bin())
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "missing",
            "--",
            "uname",
            "-a",
        ])
        .output()
        .unwrap();
    assert_eq!(out_zero.status.code(), Some(1));
}
