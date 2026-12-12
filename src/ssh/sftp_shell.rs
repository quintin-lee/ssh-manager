use crate::config::secret::expand_tilde;
use crate::error::AppError;
use crate::ssh::sftp::{
    format_byte_size, format_permissions, remote_join, remote_parent, sanitize_relative_component,
    SftpClient,
};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SftpShellCmd {
    Empty,
    Help,
    Pwd,
    LPwd,
    Ls(Option<String>),
    LLs(Option<String>),
    Cd(Option<String>),
    LCd(Option<PathBuf>),
    Get {
        recursive: bool,
        remote: String,
        local: Option<PathBuf>,
    },
    Put {
        recursive: bool,
        local: PathBuf,
        remote: Option<String>,
    },
    Mkdir(String),
    Rm {
        recursive: bool,
        path: String,
    },
    Rmdir(String),
    Rename {
        old: String,
        new: String,
    },
    Chmod {
        mode: u32,
        path: String,
    },
    Exit,
}

pub struct SftpShellState {
    pub remote_cwd: String,
    pub remote_home: String,
    pub remote_prev: Option<String>,
    pub local_cwd: PathBuf,
    pub local_prev: Option<PathBuf>,
}

impl SftpShellState {
    pub fn new(remote_home: String, local_cwd: PathBuf) -> Self {
        Self {
            remote_cwd: remote_home.clone(),
            remote_home,
            remote_prev: None,
            local_cwd,
            local_prev: None,
        }
    }
    pub fn resolve_remote(&self, raw: &str) -> String {
        if raw.starts_with('/') {
            raw.to_string()
        } else if raw == "~" {
            self.remote_home.clone()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            remote_join(&self.remote_home, rest)
        } else if raw == ".." {
            remote_parent(&self.remote_cwd)
        } else if raw == "." {
            self.remote_cwd.clone()
        } else {
            remote_join(&self.remote_cwd, raw)
        }
    }

    pub fn resolve_local(&self, raw: &std::path::Path) -> PathBuf {
        if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.local_cwd.join(raw)
        }
    }
}

fn split_shell_words(line: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut has_token = false;

    for ch in line.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            has_token = true;
            continue;
        }
        if ch == '\\' && !in_single {
            escape = true;
            has_token = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            has_token = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            has_token = true;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if has_token {
                args.push(std::mem::take(&mut cur));
                has_token = false;
            }
            continue;
        }
        cur.push(ch);
        has_token = true;
    }

    if escape {
        return Err("Unclosed backslash escape at end of command line".to_string());
    }
    if in_single || in_double {
        return Err("Unclosed quote".to_string());
    }
    if has_token {
        args.push(cur);
    }
    Ok(args)
}

/// Parse one interactive `sftp>` command line into a structured [`SftpShellCmd`].
pub fn parse_sftp_command(line: &str) -> Result<SftpShellCmd, String> {
    let tokens = split_shell_words(line)?;
    if tokens.is_empty() {
        return Ok(SftpShellCmd::Empty);
    }

    let op = tokens[0].to_ascii_lowercase();
    let rest = &tokens[1..];
    match op.as_str() {
        "help" | "?" => Ok(SftpShellCmd::Help),
        "pwd" => Ok(SftpShellCmd::Pwd),
        "lpwd" => Ok(SftpShellCmd::LPwd),
        "exit" | "quit" | "bye" => Ok(SftpShellCmd::Exit),
        "ls" | "dir" => Ok(SftpShellCmd::Ls(rest.first().cloned())),
        "lls" => Ok(SftpShellCmd::LLs(rest.first().cloned())),
        "cd" => Ok(SftpShellCmd::Cd(rest.first().cloned())),
        "lcd" => Ok(SftpShellCmd::LCd(rest.first().map(PathBuf::from))),
        "mkdir" => {
            let target = rest.first().ok_or("Usage: mkdir <remote_dir>")?;
            Ok(SftpShellCmd::Mkdir(target.clone()))
        }
        "rmdir" => {
            let target = rest.first().ok_or("Usage: rmdir <remote_dir>")?;
            Ok(SftpShellCmd::Rmdir(target.clone()))
        }
        "rename" | "mv" => {
            if rest.len() < 2 {
                return Err("Usage: rename <old_path> <new_path>".to_string());
            }
            Ok(SftpShellCmd::Rename {
                old: rest[0].clone(),
                new: rest[1].clone(),
            })
        }
        "chmod" => {
            if rest.len() < 2 {
                return Err("Usage: chmod <octal_mode> <remote_path>".to_string());
            }
            let mode = u32::from_str_radix(rest[0].trim_start_matches("0o"), 8)
                .map_err(|_| format!("Invalid octal permission '{}'", rest[0]))?;
            if mode > 0o7777 {
                return Err(format!("Permission out of range: '{}'", rest[0]));
            }
            Ok(SftpShellCmd::Chmod {
                mode,
                path: rest[1].clone(),
            })
        }
        "rm" => {
            let (recursive, pos) = parse_recursive_flag(rest);
            let target = pos.first().ok_or("Usage: rm [-r] <remote_path>")?;
            Ok(SftpShellCmd::Rm {
                recursive,
                path: target.clone(),
            })
        }
        "get" => {
            let (recursive, pos) = parse_recursive_flag(rest);
            let remote = pos.first().ok_or("Usage: get [-r] <remote> [local]")?;
            Ok(SftpShellCmd::Get {
                recursive,
                remote: remote.clone(),
                local: pos.get(1).map(PathBuf::from),
            })
        }
        "put" => {
            let (recursive, pos) = parse_recursive_flag(rest);
            let local = pos.first().ok_or("Usage: put [-r] <local> [remote]")?;
            Ok(SftpShellCmd::Put {
                recursive,
                local: PathBuf::from(local),
                remote: pos.get(1).cloned(),
            })
        }
        other => Err(format!(
            "Unknown SFTP command: '{other}' (type help to see available commands)"
        )),
    }
}

fn parse_recursive_flag(args: &[String]) -> (bool, Vec<String>) {
    let mut recursive = false;
    let mut positional = Vec::new();
    for arg in args {
        if arg == "-r" || arg == "-R" || arg == "--recursive" {
            recursive = true;
        } else {
            positional.push(arg.clone());
        }
    }
    (recursive, positional)
}

/// Execute a single parsed [`SftpShellCmd`] against `client` and update `state`.
/// Returns `Ok(true)` to continue the interactive loop or `Ok(false)` to exit.
pub async fn execute_sftp_shell_cmd(
    client: &SftpClient,
    state: &mut SftpShellState,
    cmd: SftpShellCmd,
) -> Result<bool, AppError> {
    let mut out = io::stdout();
    execute_sftp_shell_cmd_to(client, state, cmd, &mut out).await
}

async fn execute_sftp_shell_cmd_to(
    client: &SftpClient,
    state: &mut SftpShellState,
    cmd: SftpShellCmd,
    out: &mut dyn Write,
) -> Result<bool, AppError> {
    match cmd {
        SftpShellCmd::Empty => {}
        SftpShellCmd::Exit => return Ok(false),
        SftpShellCmd::Help => {
            writeln!(
                out,
                "Available commands:\n  pwd / lpwd             Show remote / local current directory\n  cd / lcd [dir|~|-]     Switch remote / local directory\n  ls / lls [path]        List remote / local files\n  get [-r] <rem> [loc]   Download file or directory\n  put [-r] <loc> [rem]   Upload file or directory\n  mkdir / rmdir <dir>    Create / delete empty directory\n  rm [-r] <path>         Delete remote file (add -r to recursively delete)\n  rename <old> <new>     Rename/move remote path\n  chmod <mode> <path>    Modify remote permission (e.g. chmod 755 run.sh)\n  exit / quit / bye      Exit SFTP session"
            )?;
        }
        SftpShellCmd::Pwd => writeln!(out, "Remote working directory: {}", state.remote_cwd)?,
        SftpShellCmd::LPwd => writeln!(
            out,
            "Local working directory: {}",
            state.local_cwd.display()
        )?,
        SftpShellCmd::Cd(opt) => {
            let is_dash = opt.as_deref().is_some_and(|s| s.trim() == "-");
            let target = match opt.as_deref().map(str::trim) {
                Some("-") => state
                    .remote_prev
                    .clone()
                    .ok_or_else(|| AppError::Message("No previous remote directory".to_string()))?,
                Some(p) => state.resolve_remote(p),
                None => state.remote_home.clone(),
            };
            let canonical = client.canonicalize(&target).await?;
            if !client.is_dir(&canonical).await {
                return Err(AppError::Message(format!("Remote directory does not exist: {canonical}")));
            }
            if canonical != state.remote_cwd {
                state.remote_prev = Some(state.remote_cwd.clone());
                state.remote_cwd = canonical;
            }
            if is_dash {
                writeln!(out, "{}", state.remote_cwd)?;
            }
        }
        SftpShellCmd::LCd(opt) => {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            let raw_str = opt.as_ref().map(|p| p.to_string_lossy().trim().to_string());
            let is_dash = raw_str.as_deref() == Some("-");
            let next = match raw_str.as_deref() {
                None | Some("~") => home,
                Some("-") => state
                    .local_prev
                    .clone()
                    .ok_or_else(|| AppError::Message("No previous local directory".to_string()))?,
                Some(s) if s.starts_with("~/") => expand_tilde(s, &home),
                Some(s) => state.resolve_local(std::path::Path::new(s)),
            };
            if !next.is_dir() {
                return Err(AppError::Message(format!(
                    "Local directory does not exist: {}",
                    next.display()
                )));
            }
            let canonical = next.canonicalize().unwrap_or(next);
            if canonical != state.local_cwd {
                state.local_prev = Some(state.local_cwd.clone());
                state.local_cwd = canonical;
            }
            if is_dash {
                writeln!(out, "{}", state.local_cwd.display())?;
            }
        }
        SftpShellCmd::Ls(opt) => {
            let target = opt
                .as_deref()
                .map(|p| state.resolve_remote(p))
                .unwrap_or_else(|| state.remote_cwd.clone());
            let entries = client.list_dir(&target).await?;
            for entry in entries {
                let perm = format_permissions(entry.permissions, entry.is_dir, entry.is_symlink);
                let size = if entry.is_dir {
                    "<DIR>".to_string()
                } else {
                    format_byte_size(entry.size)
                };
                let suffix = if entry.is_dir { "/" } else { "" };
                writeln!(out, "{perm} {:>8}  {}{suffix}", size, entry.name)?;
            }
        }
        SftpShellCmd::LLs(opt) => {
            let target = opt
                .map(PathBuf::from)
                .map(|p| state.resolve_local(&p))
                .unwrap_or_else(|| state.local_cwd.clone());
            let mut names = Vec::new();
            for entry in fs::read_dir(&target)? {
                let entry = entry?;
                let meta = entry
                    .metadata()
                    .or_else(|_| fs::symlink_metadata(entry.path()))?;
                let name = entry.file_name().to_string_lossy().to_string();
                let suffix = if meta.is_dir() { "/" } else { "" };
                names.push(format!("{name}{suffix}"));
            }
            names.sort();
            for item in names {
                writeln!(out, "{item}")?;
            }
        }
        SftpShellCmd::Mkdir(path) => {
            let resolved = state.resolve_remote(&path);
            client.mkdir(&resolved).await?;
            writeln!(out, "Created directory: {resolved}")?;
        }
        SftpShellCmd::Rmdir(path) => {
            let resolved = state.resolve_remote(&path);
            client.remove_dir(&resolved).await?;
            writeln!(out, "Deleted empty directory: {resolved}")?;
        }
        SftpShellCmd::Rm { recursive, path } => {
            let resolved = state.resolve_remote(&path);
            if recursive {
                client.remove_recursive(&resolved).await?;
            } else {
                client.remove_file(&resolved).await?;
            }
            writeln!(out, "Deleted: {resolved}")?;
        }
        SftpShellCmd::Rename { old, new } => {
            let old_r = state.resolve_remote(&old);
            let new_r = state.resolve_remote(&new);
            client.rename(&old_r, &new_r).await?;
            writeln!(out, "Renamed: {old_r} -> {new_r}")?;
        }
        SftpShellCmd::Chmod { mode, path } => {
            let resolved = state.resolve_remote(&path);
            client.chmod(&resolved, mode).await?;
            writeln!(out, "Changed permissions: {resolved} -> {:03o}", mode & 0o7777)?;
        }
        SftpShellCmd::Get {
            recursive,
            remote,
            local,
        } => {
            let remote_abs = state.resolve_remote(&remote);
            let local_dest = match local {
                Some(p) => state.resolve_local(&p),
                None => {
                    let base = remote_abs
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or("");
                    let safe = sanitize_relative_component(base)?;
                    state.local_cwd.join(safe)
                }
            };
            let cancel = AtomicBool::new(false);
            let mut noop = |_| {};
            let summary = client
                .download_path(&remote_abs, &local_dest, recursive, &cancel, &mut noop)
                .await?;
            writeln!(
                out,
                "Downloaded {remote_abs} -> {} ({} files, {} bytes)",
                local_dest.display(),
                summary.files,
                summary.bytes
            )?;
        }
        SftpShellCmd::Put {
            recursive,
            local,
            remote,
        } => {
            let local_src = state.resolve_local(&local);
            let remote_dest = match remote {
                Some(r) => state.resolve_remote(&r),
                None => {
                    let fname = local_src
                        .file_name()
                        .and_then(|s| s.to_str())
                        .ok_or_else(|| AppError::Message("Cannot get local filename".to_string()))?;
                    remote_join(&state.remote_cwd, fname)
                }
            };
            let cancel = AtomicBool::new(false);
            let mut noop = |_| {};
            let summary = client
                .upload_path(&local_src, &remote_dest, recursive, &cancel, &mut noop)
                .await?;
            writeln!(
                out,
                "Uploaded {} -> {remote_dest} ({} files, {} bytes)",
                local_src.display(),
                summary.files,
                summary.bytes
            )?;
        }
    }
    Ok(true)
}

/// Run an interactive `sftp>` prompt session on stdio over `client`.
pub async fn run_sftp_shell(client: SftpClient, node_name: &str) -> Result<i32, AppError> {
    let remote_home = client
        .canonicalize(".")
        .await
        .unwrap_or_else(|_| "/".to_string());
    let local_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut state = SftpShellState::new(remote_home, local_cwd);

    println!(
        "Connected to {node_name} SFTP (remote directory: {}, type help to see commands)",
        state.remote_cwd
    );

    let mut reader = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    loop {
        print!("sftp:{}:{}> ", node_name, state.remote_cwd);
        let _ = io::stdout().flush();
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            println!();
            break;
        }
        match parse_sftp_command(line.trim()) {
            Ok(cmd) => match execute_sftp_shell_cmd(&client, &mut state, cmd).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(err) => eprintln!("Error: {err}"),
            },
            Err(err) => eprintln!("Syntax error: {err}"),
        }
    }

    let _ = client.close().await;
    Ok(0)
}
