use crate::error::AppError;
use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub enum SessionIo {
    Stdio,
    Piped {
        stdin: Box<dyn AsyncRead + Unpin + Send>,
        stdout: Box<dyn AsyncWrite + Unpin + Send>,
        cols: u32,
        rows: u32,
    },
}

struct RawModeGuard {
    active: bool,
}

impl RawModeGuard {
    fn enter() -> Self {
        let active = crossterm::terminal::enable_raw_mode().is_ok();
        Self { active }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

pub async fn run_interactive_session(
    mut channel: Channel<Msg>,
    io: SessionIo,
) -> Result<i32, AppError> {
    let (term, init_cols, init_rows, mut stdin_reader, mut stdout_writer, _raw_guard, is_stdio) =
        match io {
            SessionIo::Stdio => {
                let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
                let term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());
                let guard = RawModeGuard::enter();
                (
                    term,
                    cols as u32,
                    rows as u32,
                    Box::new(tokio::io::stdin()) as Box<dyn AsyncRead + Unpin + Send>,
                    Box::new(tokio::io::stdout()) as Box<dyn AsyncWrite + Unpin + Send>,
                    Some(guard),
                    true,
                )
            }
            SessionIo::Piped {
                stdin,
                stdout,
                cols,
                rows,
            } => (
                "xterm-256color".to_string(),
                cols,
                rows,
                stdin,
                stdout,
                None,
                false,
            ),
        };

    channel
        .request_pty(false, &term, init_cols, init_rows, 0, 0, &[])
        .await?;
    channel.request_shell(true).await?;

    let mut sigwinch = if is_stdio {
        Some(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::window_change(),
        )?)
    } else {
        None
    };

    let mut stdin_buf = [0u8; 4096];
    let mut stdin_closed = false;
    let mut exit_code: i32 = 0;

    loop {
        tokio::select! {
            read_res = stdin_reader.read(&mut stdin_buf), if !stdin_closed => {
                match read_res {
                    Ok(0) => {
                        stdin_closed = true;
                        let _ = channel.eof().await;
                    }
                    Ok(n) => {
                        if channel.data(&stdin_buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        stdout_writer.write_all(&data).await?;
                        stdout_writer.flush().await?;
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        stdout_writer.write_all(&data).await?;
                        stdout_writer.flush().await?;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = exit_status as i32;
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                        break;
                    }
                    _ => {}
                }
            }
            _ = async {
                if let Some(ref mut sig) = sigwinch {
                    sig.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                if let Ok((cols, rows)) = crossterm::terminal::size() {
                    let _ = channel.window_change(cols as u32, rows as u32, 0, 0).await;
                }
            }
        }
    }

    let _ = stdout_writer.flush().await;
    Ok(exit_code)
}
