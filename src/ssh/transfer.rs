use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::{
    exec_node_command_with_options, ConnectOptions, ExecIo, InteractionPrompt, SharedBufferWriter,
};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct SyncFileReader(fs::File);

impl AsyncRead for SyncFileReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let mut scratch = vec![0u8; buf.remaining().min(16 * 1024)];
        match self.0.read(&mut scratch) {
            Ok(n) => {
                buf.put_slice(&scratch[..n]);
                Poll::Ready(Ok(()))
            }
            Err(e) => Poll::Ready(Err(e)),
        }
    }
}

struct SyncFileWriter(fs::File);

impl AsyncWrite for SyncFileWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Poll::Ready(self.0.write(buf))
    }

    fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(self.0.flush())
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(self.0.flush())
    }
}

/// Escape a POSIX shell argument safely using single quotes (`'` -> `'\''`).
pub fn shell_single_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Upload `local_path` to `remote_path` on `node` by streaming over an SSH `exec` channel.
pub async fn upload_file_to_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    local_path: &Path,
    remote_path: &str,
    opts: ConnectOptions,
) -> Result<u64, AppError> {
    if !local_path.is_file() {
        return Err(AppError::Message(format!(
            "待上传本地文件不存在或不是普通文件: {}",
            local_path.display()
        )));
    }
    if remote_path.trim().is_empty() {
        return Err(AppError::Message("远程目标路径不能为空".to_string()));
    }

    let meta = fs::metadata(local_path)?;
    let total_bytes = meta.len();
    let file = fs::File::open(local_path)?;

    let out_buf = Arc::new(Mutex::new(Vec::new()));
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let io = ExecIo::Piped {
        stdin: Box::new(SyncFileReader(file)),
        stdout: Box::new(SharedBufferWriter(out_buf)),
        stderr: Box::new(SharedBufferWriter(Arc::clone(&err_buf))),
    };

    let cmd = format!("cat > {}", shell_single_quote(remote_path));
    let code =
        exec_node_command_with_options(cfg, node, known_hosts_path, prompter, &cmd, io, opts)
            .await?;
    if code != 0 {
        let stderr = String::from_utf8_lossy(&err_buf.lock().unwrap())
            .trim()
            .to_string();
        return Err(AppError::Message(if stderr.is_empty() {
            format!("远程上传失败 (exit {code})")
        } else {
            format!("远程上传失败 (exit {code}): {stderr}")
        }));
    }

    Ok(total_bytes)
}

fn temp_download_path(dest: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let tmp_name = format!(".{name}.sshm-tmp.{pid}.{seq}");
    match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

/// Download `remote_path` from `node` into `local_path` atomically using a temporary staging file.
pub async fn download_file_from_node(
    cfg: &ConfigFile,
    node: &Node,
    known_hosts_path: &Path,
    prompter: &dyn InteractionPrompt,
    remote_path: &str,
    local_path: &Path,
    opts: ConnectOptions,
) -> Result<u64, AppError> {
    if remote_path.trim().is_empty() {
        return Err(AppError::Message("远程源路径不能为空".to_string()));
    }
    if let Some(parent) = local_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_download_path(local_path);
    let tmp_file = fs::File::create(&tmp_path)?;

    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let io = ExecIo::Piped {
        stdin: Box::new(tokio::io::empty()),
        stdout: Box::new(SyncFileWriter(tmp_file)),
        stderr: Box::new(SharedBufferWriter(Arc::clone(&err_buf))),
    };

    let cmd = format!("cat {}", shell_single_quote(remote_path));
    let res =
        exec_node_command_with_options(cfg, node, known_hosts_path, prompter, &cmd, io, opts).await;
    match res {
        Ok(0) => {
            let meta = fs::metadata(&tmp_path)?;
            let bytes = meta.len();
            fs::rename(&tmp_path, local_path)?;
            Ok(bytes)
        }
        Ok(code) => {
            let _ = fs::remove_file(&tmp_path);
            let stderr = String::from_utf8_lossy(&err_buf.lock().unwrap())
                .trim()
                .to_string();
            Err(AppError::Message(if stderr.is_empty() {
                format!("远程下载失败 (exit {code})")
            } else {
                format!("远程下载失败 (exit {code}): {stderr}")
            }))
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}
