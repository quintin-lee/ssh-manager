use clap::Parser;
use serde::Serialize;
use ssh_manager::cli::{print_help, CliArgs, OutputFormat};
use ssh_manager::config::model::{node_matches_filter, parse_config_str, validate_config_str};
use ssh_manager::config::writer::append_node_preserving_comments;
use ssh_manager::config::{
    backup_config, enforce_permissions_600, init_config, resolve_existing_config,
};
use ssh_manager::error::{AppError, VERSION};
use ssh_manager::history::{default_history_path, record_connection};
use ssh_manager::import_export::{export_ssh_config_str, import_ssh_config_from_path};
use ssh_manager::ssh::{
    default_known_hosts_path, download_path_from_node, exec_nodes_parallel, format_byte_size,
    parse_dynamic_forward, parse_local_forward, parse_remote_forward, parse_tunnel_rule,
    run_node_with_forwards, run_sftp_shell, upload_path_to_node, upload_path_to_nodes_parallel,
    ConnectOptions, ExecIo, ForwardConfig, SessionIo, SftpClient, TransferProgress, TtyPrompter,
    TunnelRule, TunnelSessionMode,
};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
struct JsonNodeItem<'a> {
    id: usize,
    name: &'a str,
    group: &'a str,
    host: &'a str,
    port: u16,
    #[serde(rename = "type")]
    auth_type: &'a str,
    tags: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    jump: Option<&'a str>,
}

fn print_prefixed_output(name: &str, text: &str, to_stderr: bool) {
    for line in text.lines() {
        if to_stderr {
            eprintln!("[{name}] {line}");
        } else {
            println!("[{name}] {line}");
        }
    }
}

fn run() -> Result<i32, AppError> {
    let args = match CliArgs::try_parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };

    if args.help {
        print_help();
        return Ok(0);
    }

    if args.version {
        println!("SSH Manager v{VERSION}");
        return Ok(0);
    }

    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let env_conf = std::env::var("SSH_MANAGER_CONFIG").ok();

    if args.validate {
        let target =
            resolve_existing_config(args.config.as_deref(), env_conf.as_deref(), &home, &cwd);
        let Some(path) = target.as_ref().filter(|p| p.is_file()).cloned() else {
            let shown = target
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.config/ssh-manager/config.yaml".to_string());
            return Err(AppError::ConfigNotFound(shown));
        };
        let raw = fs::read_to_string(&path)
            .map_err(|_| AppError::ConfigUnreadable(path.display().to_string()))?;
        let cfg = validate_config_str(&raw)?;
        println!("配置有效: {} 个节点", cfg.nodes.len());
        return Ok(0);
    }

    if let Some(ssh_path_raw) = args.import_ssh_config {
        let ssh_path = if ssh_path_raw.trim().is_empty() {
            home.join(".ssh").join("config")
        } else {
            PathBuf::from(ssh_path_raw)
        };
        if !ssh_path.is_file() {
            return Err(AppError::Message(format!(
                "SSH config not found: {}",
                ssh_path.display()
            )));
        }

        let resolved = init_config(args.config.as_deref(), env_conf.as_deref(), &home, &cwd)?;
        for note in &resolved.notes {
            eprintln!("{note}");
        }
        let raw_cfg = fs::read_to_string(&resolved.path)?;
        let existing = parse_config_str(&raw_cfg)?;
        let (imported, skipped) = import_ssh_config_from_path(&ssh_path, &existing, &home)?;

        if !imported.is_empty() {
            backup_config(&resolved.path)?;
            let mut updated = raw_cfg;
            for node in &imported {
                updated = append_node_preserving_comments(&updated, node);
            }
            fs::write(&resolved.path, updated)?;
            let _ = enforce_permissions_600(&resolved.path);
            let skipped_note = if skipped > 0 {
                format!(" (跳过 {skipped} 个重复项)")
            } else {
                String::new()
            };
            println!(
                "从 {} 导入了 {} 个主机{skipped_note}",
                ssh_path.display(),
                imported.len()
            );
        } else if skipped > 0 {
            println!("所有 {skipped} 个主机均已存在，未重复导入");
        } else {
            println!("未找到可导入的主机条目");
        }
        return Ok(0);
    }

    if args.export_ssh_config {
        let resolved = init_config(args.config.as_deref(), env_conf.as_deref(), &home, &cwd)?;
        let raw = fs::read_to_string(&resolved.path)?;
        let cfg = parse_config_str(&raw)?;
        print!("{}", export_ssh_config_str(&cfg));
        return Ok(0);
    }

    if args.list {
        let resolved = init_config(args.config.as_deref(), env_conf.as_deref(), &home, &cwd)?;
        let raw = fs::read_to_string(&resolved.path)?;
        let cfg = parse_config_str(&raw)?;
        match args.format {
            OutputFormat::Json => {
                println!("[");
                for (idx, node) in cfg.nodes.iter().enumerate() {
                    let item = JsonNodeItem {
                        id: idx + 1,
                        name: &node.name,
                        group: &node.group,
                        host: &node.host,
                        port: node.port,
                        auth_type: node.auth_type.as_str(),
                        tags: &node.tags,
                        jump: node.jump.as_deref(),
                    };
                    let line = serde_json::to_string(&item)
                        .map_err(|e| AppError::Message(e.to_string()))?;
                    if idx + 1 < cfg.nodes.len() {
                        println!("  {line},");
                    } else {
                        println!("  {line}");
                    }
                }
                println!("]");
            }
            OutputFormat::Text => {
                for (idx, node) in cfg.nodes.iter().enumerate() {
                    let id = idx + 1;
                    let tags_suffix = if node.tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [tags:{}]", node.tags)
                    };
                    let jump_suffix = node
                        .jump
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|j| format!(" [jump:{j}]"))
                        .unwrap_or_default();
                    println!(
                        "[{id}] {} ({}:{}) [{}] [{}]{tags_suffix}{jump_suffix}",
                        node.name,
                        node.host,
                        node.port,
                        node.group,
                        node.auth_type.as_str()
                    );
                }
            }
        }
        return Ok(0);
    }

    let local_forwards = args
        .local_forwards
        .iter()
        .map(|s| parse_local_forward(s))
        .collect::<Result<Vec<_>, _>>()?;
    let dynamic_forwards = args
        .dynamic_forwards
        .iter()
        .map(|s| parse_dynamic_forward(s))
        .collect::<Result<Vec<_>, _>>()?;
    let remote_forwards = args
        .remote_forwards
        .iter()
        .map(|s| parse_remote_forward(s))
        .collect::<Result<Vec<_>, _>>()?;
    if args.keyword.is_none()
        && (!local_forwards.is_empty()
            || !dynamic_forwards.is_empty()
            || !remote_forwards.is_empty()
            || args.no_shell
            || args.sftp
            || args.put.is_some()
            || args.get.is_some())
    {
        return Err(AppError::Message(
            "-L / -D / -R / -N / --sftp / --put / --get 需要指定目标节点关键词".to_string(),
        ));
    }

    let resolved = init_config(args.config.as_deref(), env_conf.as_deref(), &home, &cwd)?;

    if let Some(keyword) = args.keyword {
        for note in &resolved.notes {
            eprintln!("{note}");
        }
        let raw = fs::read_to_string(&resolved.path)?;
        let cfg = parse_config_str(&raw)?;
        let matches: Vec<(usize, &_)> = cfg
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| node_matches_filter(n, &keyword, None))
            .collect();

        match matches.len() {
            0 => return Err(AppError::Message(format!("无匹配节点: {keyword}"))),
            _ if args.put.is_some() => {
                let put_args = args.put.unwrap();
                let local = PathBuf::from(&put_args[0]);
                let remote = &put_args[1];
                let known_hosts = default_known_hosts_path(&home);
                let rt = tokio::runtime::Runtime::new()?;
                if matches.len() == 1 {
                    let (_idx, node) = matches[0];
                    let cancel = AtomicBool::new(false);
                    let is_tty = io::stderr().is_terminal();
                    let mut progress_cb = make_tty_progress_cb("上传", &node.name);
                    let summary = rt.block_on(upload_path_to_node(
                        &cfg,
                        node,
                        &known_hosts,
                        &TtyPrompter,
                        &local,
                        remote,
                        args.recursive,
                        ConnectOptions::for_node(node),
                        &cancel,
                        is_tty.then_some(&mut progress_cb),
                    ))?;
                    if is_tty {
                        eprintln!();
                    }
                    println!(
                        "已上传 {} -> {}:{remote} ({} 文件, {} 字节)",
                        local.display(),
                        node.name,
                        summary.files,
                        summary.bytes
                    );
                    return Ok(0);
                }

                let target_nodes: Vec<_> = matches.iter().map(|(_, n)| (*n).clone()).collect();
                let outcomes = rt.block_on(upload_path_to_nodes_parallel(
                    &cfg,
                    &target_nodes,
                    &known_hosts,
                    Arc::new(TtyPrompter),
                    &local,
                    remote,
                    args.recursive,
                    args.parallel,
                    ConnectOptions::default(),
                ));
                match args.format {
                    OutputFormat::Json => {
                        let json = serde_json::to_string_pretty(&outcomes)
                            .map_err(|e| AppError::Message(e.to_string()))?;
                        println!("{json}");
                    }
                    OutputFormat::Text => {
                        for o in &outcomes {
                            if o.ok {
                                println!("[{}] 已上传 {} 文件 ({} 字节)", o.node, o.files, o.bytes);
                            } else if let Some(err) = &o.error {
                                eprintln!("[{}] 上传失败: {err}", o.node);
                            }
                        }
                    }
                }
                let all_ok = outcomes.iter().all(|o| o.ok);
                return Ok(if all_ok { 0 } else { 1 });
            }
            1 if args.get.is_some() => {
                let (_idx, node) = matches[0];
                let get_args = args.get.unwrap();
                let remote = &get_args[0];
                let local = PathBuf::from(&get_args[1]);
                let known_hosts = default_known_hosts_path(&home);
                let rt = tokio::runtime::Runtime::new()?;
                let cancel = AtomicBool::new(false);
                let is_tty = io::stderr().is_terminal();
                let mut progress_cb = make_tty_progress_cb("下载", &node.name);
                let summary = rt.block_on(download_path_from_node(
                    &cfg,
                    node,
                    &known_hosts,
                    &TtyPrompter,
                    remote,
                    &local,
                    args.recursive,
                    ConnectOptions::for_node(node),
                    &cancel,
                    is_tty.then_some(&mut progress_cb),
                ))?;
                if is_tty {
                    eprintln!();
                }
                println!(
                    "已下载 {}:{remote} -> {} ({} 文件, {} 字节)",
                    node.name,
                    local.display(),
                    summary.files,
                    summary.bytes
                );
                return Ok(0);
            }
            count if args.get.is_some() => {
                return Err(AppError::Message(format!(
                    "--get 下载需要唯一匹配节点（当前匹配 {count} 个），请使用更精确的关键词"
                )));
            }
            1 if args.sftp => {
                let (_idx, node) = matches[0];
                let known_hosts = default_known_hosts_path(&home);
                let rt = tokio::runtime::Runtime::new()?;
                let client = rt.block_on(SftpClient::connect_node(
                    &cfg,
                    node,
                    &known_hosts,
                    &home,
                    &TtyPrompter,
                    ConnectOptions::for_node(node),
                ))?;
                return rt.block_on(run_sftp_shell(client, &node.name));
            }
            count if args.sftp => {
                return Err(AppError::Message(format!(
                    "--sftp 交互模式需要唯一匹配节点（当前匹配 {count} 个），请使用更精确的关键词"
                )));
            }
            1 if args.command.is_empty() || args.format == OutputFormat::Text => {
                let (_idx, node) = matches[0];
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                let _ = record_connection(&default_history_path(&home), &node.name, &node.host, ts);
                let known_hosts = default_known_hosts_path(&home);
                let rt = tokio::runtime::Runtime::new()?;
                let mode = if args.no_shell && args.command.is_empty() {
                    eprintln!("建立隧道连接: {} ({}:{})", node.name, node.host, node.port);
                    TunnelSessionMode::NoCommand
                } else if args.command.is_empty() {
                    println!("连接: {} ({}:{})", node.name, node.host, node.port);
                    TunnelSessionMode::Interactive(SessionIo::Stdio)
                } else {
                    TunnelSessionMode::Exec {
                        command: args.command.join(" "),
                        io: ExecIo::Stdio,
                    }
                };
                let mut forwards = ForwardConfig {
                    locals: local_forwards,
                    dynamics: dynamic_forwards,
                    remotes: remote_forwards,
                };
                for raw_rule in &node.forwards {
                    match parse_tunnel_rule(raw_rule)? {
                        TunnelRule::Local(s) => forwards.locals.push(s),
                        TunnelRule::Dynamic(s) => forwards.dynamics.push(s),
                        TunnelRule::Remote(s) => forwards.remotes.push(s),
                    }
                }
                return rt.block_on(run_node_with_forwards(
                    &cfg,
                    node,
                    &known_hosts,
                    &TtyPrompter,
                    &forwards,
                    mode,
                    ConnectOptions::for_node(node),
                ));
            }
            _ if !args.command.is_empty() => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                let history_path = default_history_path(&home);
                let target_nodes: Vec<_> = matches
                    .iter()
                    .map(|(_, node)| {
                        let _ = record_connection(&history_path, &node.name, &node.host, ts);
                        (*node).clone()
                    })
                    .collect();
                let known_hosts = default_known_hosts_path(&home);
                let command = args.command.join(" ");
                let rt = tokio::runtime::Runtime::new()?;
                let outcomes = rt.block_on(exec_nodes_parallel(
                    &cfg,
                    &target_nodes,
                    &known_hosts,
                    Arc::new(TtyPrompter),
                    &command,
                    args.parallel,
                    ConnectOptions::default(),
                ));

                match args.format {
                    OutputFormat::Json => {
                        let json = serde_json::to_string_pretty(&outcomes)
                            .map_err(|e| AppError::Message(e.to_string()))?;
                        println!("{json}");
                    }
                    OutputFormat::Text => {
                        for outcome in &outcomes {
                            print_prefixed_output(&outcome.name, &outcome.stdout, false);
                            print_prefixed_output(&outcome.name, &outcome.stderr, true);
                            if let Some(err) = &outcome.error {
                                eprintln!("[{}] 错误: {err}", outcome.name);
                            } else if outcome.exit_code != 0 && outcome.stderr.trim().is_empty() {
                                eprintln!("[{}] 退出码: {}", outcome.name, outcome.exit_code);
                            }
                        }
                    }
                }

                let fail_code = outcomes
                    .iter()
                    .find(|o| o.error.is_some() || o.exit_code != 0)
                    .map(|o| if o.exit_code != 0 { o.exit_code } else { 1 });
                return Ok(fail_code.unwrap_or(0));
            }
            count => {
                println!("找到 {count} 个匹配节点:");
                for (idx, node) in matches {
                    println!(
                        "  [{}] {} ({}:{}) [{}]",
                        idx + 1,
                        node.name,
                        node.host,
                        node.port,
                        node.group
                    );
                }
                println!("\n请运行 sshm 进入交互界面选择，或输入更精确的关键词");
                return Ok(1);
            }
        }
    }

    ssh_manager::tui::run_tui(resolved)
}

fn make_tty_progress_cb<'a>(
    verb: &'a str,
    node_name: &'a str,
) -> impl FnMut(TransferProgress) + Send + 'a {
    move |p: TransferProgress| {
        let pct = p
            .file_bytes
            .saturating_mul(100)
            .checked_div(p.file_total)
            .unwrap_or(100)
            .min(100);
        eprint!(
            "\r{verb} [{node_name}] ({}/{}) {} {}/{} ({}%)   ",
            (p.completed_files + 1).min(p.total_files.max(1)),
            p.total_files.max(1),
            p.current_file,
            format_byte_size(p.file_bytes),
            format_byte_size(p.file_total),
            pct
        );
        let _ = io::stderr().flush();
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut stdout = std::io::stdout();
        let _ = ssh_manager::tui::write_suspend_sequence(&mut stdout);
        let _ = crossterm::terminal::disable_raw_mode();
        default_hook(info);
    }));
}

fn main() {
    install_panic_hook();
    match run() {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("{err}");
            process::exit(err.exit_code());
        }
    }
}
