use clap::Parser;
use serde::Serialize;
use ssh_manager::cli::{print_help, CliArgs, OutputFormat};
use ssh_manager::config::model::{
    node_matches_filter, parse_config_str, validate_config_str, ConfigFile, Node,
};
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
use ssh_manager::t;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Shared context for the CLI branches that run before TUI: args + home + env.
struct CliCtx<'a> {
    args: &'a CliArgs,
    home: &'a PathBuf,
    cwd: &'a PathBuf,
    env_conf: &'a Option<String>,
}

impl<'a> CliCtx<'a> {
    fn new(
        args: &'a CliArgs,
        home: &'a PathBuf,
        cwd: &'a PathBuf,
        env_conf: &'a Option<String>,
    ) -> Self {
        Self {
            args,
            home,
            cwd,
            env_conf,
        }
    }
}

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

/// 从配置文件中读取 `lang:` 字段（不存在或解析失败时返回 None）。
fn resolve_config_lang(
    cli_arg: Option<&Path>,
    env_val: Option<&str>,
    home: &Path,
    cwd: &Path,
) -> Option<String> {
    let path = ssh_manager::config::resolve_existing_config(cli_arg, env_val, home, cwd)?;
    let raw = fs::read_to_string(&path).ok()?;
    let cfg = parse_config_str(&raw).ok()?;
    cfg.lang.filter(|s| !s.trim().is_empty())
}

fn run() -> Result<i32, AppError> {
    let args = match CliArgs::try_parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };

    // 初始化 i18n：优先级 CLI --lang > 环境变量 SSH_MANAGER_LANG > 配置文件 lang: 字段 > 默认 en-US
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let env_conf = std::env::var("SSH_MANAGER_CONFIG").ok();
    let config_lang = resolve_config_lang(args.config.as_deref(), env_conf.as_deref(), &home, &cwd);
    let locale = args
        .lang
        .clone()
        .or_else(|| std::env::var("SSH_MANAGER_LANG").ok())
        .or(config_lang)
        .unwrap_or_else(|| "en-US".to_string());
    let _ = ssh_manager::i18n::I18n::init(&locale);

    if args.help {
        print_help();
        return Ok(0);
    }

    if args.version {
        println!("{}", t!("cli.version_line").replace("{VERSION}", VERSION));
        return Ok(0);
    }

    let ctx = CliCtx::new(&args, &home, &cwd, &env_conf);

    if args.validate {
        return handle_validate(&ctx);
    }
    if args.import_ssh_config.is_some() {
        return handle_import_ssh_config(&ctx);
    }
    if args.export_ssh_config {
        return handle_export_ssh_config(&ctx);
    }
    if args.list {
        return handle_list(&ctx);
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
    let has_tunnel_or_ops = !local_forwards.is_empty()
        || !dynamic_forwards.is_empty()
        || !remote_forwards.is_empty()
        || args.no_shell
        || args.sftp
        || args.put.is_some()
        || args.get.is_some();

    if args.keyword.is_none() && has_tunnel_or_ops {
        return Err(AppError::Message(t!("ui.cli.keyword_required").to_string()));
    }

    let resolved = init_config(args.config.as_deref(), env_conf.as_deref(), &home, &cwd)?;

    if let Some(keyword) = &args.keyword {
        for note in &resolved.notes {
            eprintln!("{note}");
        }
        let raw = fs::read_to_string(&resolved.path)?;
        let cfg = parse_config_str(&raw)?;
        let matches: Vec<(usize, &Node)> = cfg
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| node_matches_filter(n, keyword, None))
            .collect();
        return dispatch_matched_nodes(&matches, &args, &cfg, &home);
    }

    ssh_manager::tui::run_tui(resolved)
}

/// `--validate`: Only validate existing config file, do not auto-create.
fn handle_validate(ctx: &CliCtx<'_>) -> Result<i32, AppError> {
    let target = resolve_existing_config(
        ctx.args.config.as_deref(),
        ctx.env_conf.as_deref(),
        ctx.home,
        ctx.cwd,
    );
    let Some(path) = target.as_ref().filter(|p| p.is_file()).cloned() else {
        let shown = target
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "~/.config/ssh-manager/config.yaml".to_string());
        return Err(AppError::ConfigNotFound(shown));
    };
    let raw = fs::read_to_string(&path)
        .map_err(|_| AppError::ConfigUnreadable(path.display().to_string()))?;
    let cfg = validate_config_str(&raw)?;
    println!(
        "{}",
        t!("ui.cli.config_valid", "count", cfg.nodes.len().to_string())
    );
    Ok(0)
}

/// `--import-ssh-config [file]`: 导入 `~/.ssh/config` 的 Host 条目,备份后写回。
fn handle_import_ssh_config(ctx: &CliCtx<'_>) -> Result<i32, AppError> {
    let raw = ctx.args.import_ssh_config.as_deref().unwrap();
    let ssh_path = if raw.trim().is_empty() {
        ctx.home.join(".ssh").join("config")
    } else {
        PathBuf::from(raw)
    };
    if !ssh_path.is_file() {
        return Err(AppError::Message(t!(
            "cli.ssh_config_not_found",
            "path",
            ssh_path.display().to_string()
        )));
    }

    let resolved = init_config(
        ctx.args.config.as_deref(),
        ctx.env_conf.as_deref(),
        ctx.home,
        ctx.cwd,
    )?;
    for note in &resolved.notes {
        eprintln!("{note}");
    }
    let raw_cfg = fs::read_to_string(&resolved.path)?;
    let existing = parse_config_str(&raw_cfg)?;
    let (imported, skipped) = import_ssh_config_from_path(&ssh_path, &existing, ctx.home)?;

    if !imported.is_empty() {
        backup_config(&resolved.path)?;
        let mut updated = raw_cfg;
        for node in &imported {
            updated = append_node_preserving_comments(&updated, node);
        }
        fs::write(&resolved.path, updated)?;
        let _ = enforce_permissions_600(&resolved.path);
        let skipped_note = if skipped > 0 {
            t!("cli.import_skipped", "skipped", &skipped.to_string())
        } else {
            String::new()
        };
        println!(
            "{}",
            t!(
                "cli.imported",
                "count",
                &imported.len().to_string(),
                "path",
                &ssh_path.display().to_string(),
                "skipped_note",
                &skipped_note
            )
        );
    } else if skipped > 0 {
        println!("{}", t!("cli.all_exist", "skipped", skipped.to_string()));
    } else {
        println!("{}", t!("cli.no_importable"));
    }
    Ok(0)
}

/// `--export-ssh-config`: 将节点导出为 `~/.ssh/config` 格式。
fn handle_export_ssh_config(ctx: &CliCtx<'_>) -> Result<i32, AppError> {
    let resolved = init_config(
        ctx.args.config.as_deref(),
        ctx.env_conf.as_deref(),
        ctx.home,
        ctx.cwd,
    )?;
    let raw = fs::read_to_string(&resolved.path)?;
    let cfg = parse_config_str(&raw)?;
    print!("{}", export_ssh_config_str(&cfg));
    Ok(0)
}

/// `--list [--format text|json]`: 列出节点。
fn handle_list(ctx: &CliCtx<'_>) -> Result<i32, AppError> {
    let resolved = init_config(
        ctx.args.config.as_deref(),
        ctx.env_conf.as_deref(),
        ctx.home,
        ctx.cwd,
    )?;
    let raw = fs::read_to_string(&resolved.path)?;
    let cfg = parse_config_str(&raw)?;
    match ctx.args.format {
        OutputFormat::Json => {
            render_list_json(&cfg)?;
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
    Ok(0)
}

fn render_list_json(cfg: &ConfigFile) -> Result<(), AppError> {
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
        let line = serde_json::to_string(&item).map_err(|e| AppError::Message(e.to_string()))?;
        if idx + 1 < cfg.nodes.len() {
            println!("  {line},");
        } else {
            println!("  {line}");
        }
    }
    println!("]");
    Ok(())
}

/// 按 keyword 匹配到的节点数 + 当前 CLI 选项,分发到 put/get/sftp/exec/默认交互。
/// Sub-functions share the same parsed forwards and home/known_hosts.
fn dispatch_matched_nodes(
    matches: &[(usize, &Node)],
    args: &CliArgs,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> Result<i32, AppError> {
    if matches.is_empty() {
        return Err(AppError::Message(t!("cli.no_match").to_string()));
    }
    if args.put.is_some() {
        return handle_put_matched(matches, args, cfg, home);
    }
    if args.get.is_some() {
        return handle_get_matched(matches, args, cfg, home);
    }
    if args.sftp {
        return handle_sftp_matched(matches, args, cfg, home);
    }
    if !args.command.is_empty() {
        return handle_exec_matched(matches, args, cfg, home);
    }
    handle_interactive_matched(matches, args, cfg, home)
}

fn handle_put_matched(
    matches: &[(usize, &Node)],
    args: &CliArgs,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> Result<i32, AppError> {
    let put_args = args.put.as_ref().unwrap();
    let local = PathBuf::from(&put_args[0]);
    let remote = &put_args[1];
    let known_hosts = default_known_hosts_path(home);
    let rt = tokio::runtime::Runtime::new()?;

    if matches.len() == 1 {
        let (_idx, node) = matches[0];
        let cancel = AtomicBool::new(false);
        let is_tty = io::stderr().is_terminal();
        let progress_label = t!("cli.progress_upload");
        let mut progress_cb = make_tty_progress_cb(progress_label.as_str(), &node.name);
        let summary = rt.block_on(upload_path_to_node(
            cfg,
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
            "{}",
            t!(
                "cli.uploaded_summary",
                "local",
                local.display().to_string(),
                "host",
                node.name.clone(),
                "remote",
                remote.clone(),
                "count",
                summary.files.to_string(),
                "bytes",
                summary.bytes.to_string()
            )
        );
        return Ok(0);
    }

    let target_nodes: Vec<_> = matches.iter().map(|(_, n)| (*n).clone()).collect();
    let outcomes = rt.block_on(upload_path_to_nodes_parallel(
        cfg,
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
                    println!(
                        "{}",
                        t!(
                            "cli.uploaded_node_summary",
                            "node",
                            o.node.clone(),
                            "count",
                            o.files.to_string(),
                            "bytes",
                            o.bytes.to_string()
                        )
                    );
                } else if let Some(err) = &o.error {
                    eprintln!("{}", t!("cli.upload_failed", "node", &o.node, "err", err));
                }
            }
        }
    }
    let all_ok = outcomes.iter().all(|o| o.ok);
    Ok(if all_ok { 0 } else { 1 })
}

fn handle_get_matched(
    matches: &[(usize, &Node)],
    args: &CliArgs,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> Result<i32, AppError> {
    let count = matches.len();
    if count != 1 {
        return Err(AppError::Message(t!(
            "cli.get_needs_unique",
            "count",
            count.to_string()
        )));
    }
    let (_idx, node) = matches[0];
    let get_args = args.get.as_ref().unwrap();
    let remote = &get_args[0];
    let local = PathBuf::from(&get_args[1]);
    let known_hosts = default_known_hosts_path(home);
    let rt = tokio::runtime::Runtime::new()?;
    let cancel = AtomicBool::new(false);
    let is_tty = io::stderr().is_terminal();
    let progress_label = t!("cli.progress_download");
    let mut progress_cb = make_tty_progress_cb(progress_label.as_str(), &node.name);
    let summary = rt.block_on(download_path_from_node(
        cfg,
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
        "{}",
        t!(
            "cli.downloaded_summary",
            "host",
            node.name.clone(),
            "remote",
            remote.clone(),
            "local",
            local.display().to_string(),
            "count",
            summary.files.to_string(),
            "bytes",
            summary.bytes.to_string()
        )
    );
    Ok(0)
}

fn handle_sftp_matched(
    matches: &[(usize, &Node)],
    args: &CliArgs,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> Result<i32, AppError> {
    let count = matches.len();
    if count != 1 {
        return Err(AppError::Message(t!(
            "cli.sftp_needs_unique",
            "count",
            count.to_string()
        )));
    }
    let (_idx, node) = matches[0];
    let known_hosts = default_known_hosts_path(home);
    let rt = tokio::runtime::Runtime::new()?;
    let client = rt.block_on(SftpClient::connect_node(
        cfg,
        node,
        &known_hosts,
        home,
        &TtyPrompter,
        ConnectOptions::for_node(node),
    ))?;
    let _ = args; // Keep args for future --sftp option extension
    rt.block_on(run_sftp_shell(client, &node.name))
}

/// 多节点并行 exec:记录连接历史 + 捕获结果 + 按退出码归口。
fn handle_exec_matched(
    matches: &[(usize, &Node)],
    args: &CliArgs,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> Result<i32, AppError> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let history_path = default_history_path(home);
    let target_nodes: Vec<_> = matches
        .iter()
        .map(|(_, node)| {
            let _ = record_connection(&history_path, &node.name, &node.host, ts);
            (*node).clone()
        })
        .collect();
    let known_hosts = default_known_hosts_path(home);
    let command = args.command.join(" ");
    let rt = tokio::runtime::Runtime::new()?;
    let outcomes = rt.block_on(exec_nodes_parallel(
        cfg,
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
                    eprintln!(
                        "{}",
                        t!("cli.error_node", "node", &outcome.name, "err", err)
                    );
                } else if outcome.exit_code != 0 && outcome.stderr.trim().is_empty() {
                    eprintln!(
                        "{}",
                        t!(
                            "cli.exit_code",
                            "node",
                            &outcome.name,
                            "code",
                            &outcome.exit_code.to_string()
                        )
                    );
                }
            }
        }
    }

    let fail_code = outcomes
        .iter()
        .find(|o| o.error.is_some() || o.exit_code != 0)
        .map(|o| if o.exit_code != 0 { o.exit_code } else { 1 });
    Ok(fail_code.unwrap_or(0))
}

/// 默认交互路径:
/// - 单匹配 + 无命令 + text 格式 → 打开交互式 PTY(支持 `-L`/`-D`/`-R`/`-N` 隧道)
/// - 多匹配 → 列出选项
fn handle_interactive_matched(
    matches: &[(usize, &Node)],
    args: &CliArgs,
    cfg: &ConfigFile,
    home: &std::path::Path,
) -> Result<i32, AppError> {
    let count = matches.len();
    if count > 1 && (args.command.is_empty() || args.format == OutputFormat::Text) {
        println!("{}", t!("cli.found_nodes", "count", &count.to_string()));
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
        println!("\n{}", t!("cli.run_interactive"));
        return Ok(1);
    }

    let (_idx, node) = matches[0];
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let _ = record_connection(&default_history_path(home), &node.name, &node.host, ts);
    let known_hosts = default_known_hosts_path(home);
    let rt = tokio::runtime::Runtime::new()?;

    let mode = if args.no_shell && args.command.is_empty() {
        eprintln!(
            "{}",
            t!(
                "cli.tunnel_connect",
                "name",
                &node.name,
                "host",
                &node.host,
                "port",
                &node.port.to_string()
            )
        );
        TunnelSessionMode::NoCommand
    } else if args.command.is_empty() {
        println!(
            "{}",
            t!(
                "cli.connect",
                "name",
                &node.name,
                "host",
                &node.host,
                "port",
                &node.port.to_string()
            )
        );
        TunnelSessionMode::Interactive(SessionIo::Stdio)
    } else {
        TunnelSessionMode::Exec {
            command: args.command.join(" "),
            io: ExecIo::Stdio,
        }
    };

    let forwards = collect_forwards_from_args_and_node(args, node)?;
    rt.block_on(run_node_with_forwards(
        cfg,
        node,
        &known_hosts,
        &TtyPrompter,
        &forwards,
        mode,
        ConnectOptions::for_node(node),
    ))
}

/// Merge CLI `-L` / `-D` / `-R` args with node `forwards` config into `ForwardConfig`.
fn collect_forwards_from_args_and_node(
    args: &CliArgs,
    node: &Node,
) -> Result<ForwardConfig, AppError> {
    let mut forwards = ForwardConfig {
        locals: args
            .local_forwards
            .iter()
            .map(|s| parse_local_forward(s))
            .collect::<Result<Vec<_>, _>>()?,
        dynamics: args
            .dynamic_forwards
            .iter()
            .map(|s| parse_dynamic_forward(s))
            .collect::<Result<Vec<_>, _>>()?,
        remotes: args
            .remote_forwards
            .iter()
            .map(|s| parse_remote_forward(s))
            .collect::<Result<Vec<_>, _>>()?,
    };
    for raw_rule in &node.forwards {
        match parse_tunnel_rule(raw_rule)? {
            TunnelRule::Local(s) => forwards.locals.push(s),
            TunnelRule::Dynamic(s) => forwards.dynamics.push(s),
            TunnelRule::Remote(s) => forwards.remotes.push(s),
        }
    }
    Ok(forwards)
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
