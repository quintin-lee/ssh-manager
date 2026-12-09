use crate::error::AppError;
use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

pub enum SessionIo {
    Stdio,
    Piped {
        stdin: Box<dyn AsyncRead + Unpin + Send>,
        stdout: Box<dyn AsyncWrite + Unpin + Send>,
        cols: u32,
        rows: u32,
    },
}

pub enum ExecIo {
    Stdio,
    Piped {
        stdin: Box<dyn AsyncRead + Unpin + Send>,
        stdout: Box<dyn AsyncWrite + Unpin + Send>,
        stderr: Box<dyn AsyncWrite + Unpin + Send>,
    },
}

struct NonBlockingFd {
    fd: RawFd,
    orig_flags: i32,
}

impl NonBlockingFd {
    fn new(fd: RawFd) -> io::Result<Self> {
        let orig_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if orig_flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, orig_flags })
    }
}

impl AsRawFd for NonBlockingFd {
    fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl AsFd for NonBlockingFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // Safety: `fd` remains open for the lifetime of `NonBlockingFd` (stdin or caller-owned fd).
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }
}

impl Drop for NonBlockingFd {
    fn drop(&mut self) {
        unsafe {
            libc::fcntl(self.fd, libc::F_SETFL, self.orig_flags);
        }
    }
}

pub struct AsyncFdReader {
    inner: AsyncFd<NonBlockingFd>,
}

impl AsyncFdReader {
    pub fn new(fd: RawFd) -> io::Result<Self> {
        let nb = NonBlockingFd::new(fd)?;
        // Safety: `NonBlockingFd` borrows a live open fd (e.g. STDIN_FILENO) that remains valid
        // until `AsyncFd` deregisters and drops it.
        let inner = unsafe { AsyncFd::register(nb)? };
        Ok(Self { inner })
    }
}

impl AsyncRead for AsyncFdReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let mut guard = match self.inner.poll_read_ready(cx) {
                Poll::Ready(Ok(g)) => g,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            };

            let fd = self.inner.get_ref().as_raw_fd();
            let unfilled = buf.initialize_unfilled();
            let res = unsafe {
                libc::read(
                    fd,
                    unfilled.as_mut_ptr() as *mut libc::c_void,
                    unfilled.len(),
                )
            };
            if res >= 0 {
                let n = res as usize;
                buf.advance(n);
                return Poll::Ready(Ok(()));
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            return Poll::Ready(Err(err));
        }
    }
}

struct RawModeGuard {
    active: bool,
}

impl RawModeGuard {
    fn enter() -> Self {
        let active = crossterm::terminal::enable_raw_mode().is_ok();
        let mut stdout = io::stdout();
        let _ = crossterm::execute!(stdout, crossterm::cursor::Show);
        Self { active }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        let _ = crossterm::execute!(stdout, crossterm::cursor::Show);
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
                let stdin = AsyncFdReader::new(libc::STDIN_FILENO)?;
                (
                    term,
                    cols as u32,
                    rows as u32,
                    Box::new(stdin) as Box<dyn AsyncRead + Unpin + Send>,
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
    let mut sigterm = if is_stdio {
        Some(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        )?)
    } else {
        None
    };
    let mut sighup = if is_stdio {
        Some(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::hangup(),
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
            _ = async {
                if let Some(ref mut sig) = sigterm {
                    sig.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                let _ = channel.close().await;
                exit_code = 143;
                break;
            }
            _ = async {
                if let Some(ref mut sig) = sighup {
                    sig.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                let _ = channel.close().await;
                exit_code = 129;
                break;
            }
        }
    }

    let _ = stdout_writer.flush().await;
    Ok(exit_code)
}

/// Run a non-PTY remote command over an already opened session channel (`exec` request).
pub async fn run_exec_session(
    mut channel: Channel<Msg>,
    command: &str,
    io: ExecIo,
) -> Result<i32, AppError> {
    let is_stdio = matches!(io, ExecIo::Stdio);
    let (mut stdin_reader, mut stdout_writer, mut stderr_writer): (
        Box<dyn AsyncRead + Unpin + Send>,
        Box<dyn AsyncWrite + Unpin + Send>,
        Box<dyn AsyncWrite + Unpin + Send>,
    ) = match io {
        ExecIo::Stdio => (
            Box::new(tokio::io::stdin()),
            Box::new(tokio::io::stdout()),
            Box::new(tokio::io::stderr()),
        ),
        ExecIo::Piped {
            stdin,
            stdout,
            stderr,
        } => (stdin, stdout, stderr),
    };

    channel.exec(true, command.as_bytes()).await?;

    let mut sigterm = if is_stdio {
        Some(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        )?)
    } else {
        None
    };
    let mut sighup = if is_stdio {
        Some(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::hangup(),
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
                            stdin_closed = true;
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
                    Some(ChannelMsg::ExtendedData { data, ext }) => {
                        if ext == 1 {
                            stderr_writer.write_all(&data).await?;
                            stderr_writer.flush().await?;
                        } else {
                            stdout_writer.write_all(&data).await?;
                            stdout_writer.flush().await?;
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = exit_status as i32;
                    }
                    Some(ChannelMsg::ExitSignal { .. }) => {
                        if exit_code == 0 {
                            exit_code = 128;
                        }
                    }
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => {
                        break;
                    }
                    _ => {}
                }
            }
            _ = async {
                if let Some(ref mut sig) = sigterm {
                    sig.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                let _ = channel.close().await;
                exit_code = 143;
                break;
            }
            _ = async {
                if let Some(ref mut sig) = sighup {
                    sig.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                let _ = channel.close().await;
                exit_code = 129;
                break;
            }
        }
    }

    let _ = stdout_writer.flush().await;
    let _ = stderr_writer.flush().await;
    Ok(exit_code)
}
