use crate::error::AppError;
use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn write_suspend_sequence(w: &mut impl io::Write) -> io::Result<()> {
    execute!(
        w,
        DisableBracketedPaste,
        DisableMouseCapture,
        Show,
        LeaveAlternateScreen
    )?;
    w.flush()
}

pub(crate) struct TuiScreenGuard {
    active: bool,
    mouse_enabled: bool,
}

impl TuiScreenGuard {
    pub(crate) fn enter() -> Result<Self, AppError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(
            stdout,
            EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture
        ) {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        Ok(Self {
            active: true,
            mouse_enabled: true,
        })
    }

    pub(crate) fn suspend(&mut self) {
        if self.active {
            let mut stdout = io::stdout();
            let _ = write_suspend_sequence(&mut stdout);
            let _ = disable_raw_mode();
            self.active = false;
        }
    }

    pub(crate) fn resume(&mut self) -> Result<(), AppError> {
        if !self.active {
            enable_raw_mode()?;
            let mut stdout = io::stdout();
            let res = if self.mouse_enabled {
                execute!(
                    stdout,
                    EnterAlternateScreen,
                    EnableBracketedPaste,
                    EnableMouseCapture
                )
            } else {
                execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)
            };
            if let Err(e) = res {
                let _ = disable_raw_mode();
                return Err(e.into());
            }
            self.active = true;
        }
        Ok(())
    }

    pub(crate) fn sync_mouse_capture(&mut self, enabled: bool) {
        if self.mouse_enabled == enabled {
            return;
        }
        self.mouse_enabled = enabled;
        if self.active {
            let mut stdout = io::stdout();
            if enabled {
                let _ = execute!(stdout, EnableMouseCapture);
            } else {
                let _ = execute!(stdout, DisableMouseCapture);
            }
        }
    }
}

impl Drop for TuiScreenGuard {
    fn drop(&mut self) {
        self.suspend();
    }
}

/// Load persisted sidebar width percentage (clamped `15..=65`), falling back to `34`.
pub fn load_sidebar_width_pct(config_path: &Path) -> u16 {
    let path = sidebar_width_file_for_config(config_path);
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(pct) = raw.trim().parse::<u16>() {
            return pct.clamp(
                super::render::SIDEBAR_WIDTH_MIN_PCT,
                super::render::SIDEBAR_WIDTH_MAX_PCT,
            );
        }
    }
    super::render::SIDEBAR_WIDTH_DEFAULT_PCT
}

/// Persist sidebar width percentage next to the configuration file.
pub fn save_sidebar_width_pct(config_path: &Path, pct: u16) -> Result<(), AppError> {
    let path = sidebar_width_file_for_config(config_path);
    let clamped = pct.clamp(
        super::render::SIDEBAR_WIDTH_MIN_PCT,
        super::render::SIDEBAR_WIDTH_MAX_PCT,
    );
    crate::config::write_private_atomic(&path, format!("{clamped}\n").as_bytes())?;
    Ok(())
}

fn sidebar_width_file_for_config(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".sidebar_width")
}

pub fn save_terminal_log_in_dir(
    screen: &crate::tui::terminal::TermScreen,
    node_name: &str,
    dir: &std::path::Path,
    ts: i64,
) -> Result<PathBuf, AppError> {
    let safe_name: String = node_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base = if safe_name.is_empty() {
        "session"
    } else {
        safe_name.as_str()
    };
    let path = dir.join(format!("session-{base}-{ts}.log"));
    let mut text = screen.dump_all_text();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    crate::config::write_private_atomic(&path, text.as_bytes())?;
    Ok(path)
}

pub(crate) fn copy_to_clipboard(text: &str) {
    use crate::tui::terminal::encode_osc52_copy;

    let osc52 = encode_osc52_copy(text);
    let mut stdout = io::stdout();
    let _ = stdout.write_all(osc52.as_bytes());
    let _ = stdout.flush();

    for (cmd, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
        ("pbcopy", &[][..]),
    ] {
        if let Ok(mut child) = std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let payload = text.as_bytes().to_vec();
                std::thread::spawn(move || {
                    let _ = stdin.write_all(&payload);
                });
            }
            wait_child_with_timeout(&mut child, std::time::Duration::from_millis(300));
            break;
        }
    }
}

fn wait_child_with_timeout(child: &mut std::process::Child, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}
