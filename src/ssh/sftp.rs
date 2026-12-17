use crate::config::model::{ConfigFile, Node};
use crate::error::AppError;
use crate::ssh::client::SshClientHandler;
use crate::ssh::jump::ConnectedChain;
use crate::ssh::{establish_connection, ConnectOptions, InteractionPrompt};
use crate::t;
use russh::client::Handle;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use serde::Serialize;
use std::cmp::Ordering as CmpOrdering;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const STREAM_CHUNK_SIZE: usize = 64 * 1024;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub permissions: u32,
    pub modified: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgress {
    pub current_file: String,
    pub file_bytes: u64,
    pub file_total: u64,
    pub total_files: usize,
    pub completed_files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSummary {
    pub files: usize,
    pub bytes: u64,
    pub used_sftp: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferOptions {
    pub resume: bool,
    pub skip_unchanged: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub transferred_files: usize,
    pub skipped_files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NodeTransferOutcome {
    pub node: String,
    pub host: String,
    pub ok: bool,
    pub files: usize,
    pub bytes: u64,
    pub error: Option<String>,
}

/// Join a POSIX remote base path and single child segment cleanly.
pub fn remote_join(base: &str, name: &str) -> String {
    let trimmed_name = name.trim_start_matches('/');
    if base.is_empty() || base == "." {
        return trimmed_name.to_string();
    }
    if base == "/" {
        return format!("/{trimmed_name}");
    }
    if trimmed_name.is_empty() {
        return base.trim_end_matches('/').to_string();
    }
    format!("{}/{}", base.trim_end_matches('/'), trimmed_name)
}

/// Return the POSIX parent path of `path`, preserving `/` as root.
pub fn remote_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
        None => ".".to_string(),
    }
}

/// Extract the POSIX basename component from `path` and validate it against traversal.
pub fn remote_basename(path: &str) -> Result<&str, AppError> {
    let trimmed = path.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    sanitize_relative_component(base)
}

/// Validate that a single relative entry name contains no traversal (`..`, `.`) or path separators.
pub fn sanitize_relative_component(name: &str) -> Result<&str, AppError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(AppError::Message(t!("sftp.path_traversal", "name", name)));
    }
    Ok(name)
}

/// Format Unix mode bits into a standard 10-character `drwxr-xr-x` permission string.
pub fn format_permissions(mode: u32, is_dir: bool, is_symlink: bool) -> String {
    let mut out = String::with_capacity(10);
    out.push(if is_symlink {
        'l'
    } else if is_dir {
        'd'
    } else {
        '-'
    });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        out.push(if (bits & 0o4) != 0 { 'r' } else { '-' });
        out.push(if (bits & 0o2) != 0 { 'w' } else { '-' });
        out.push(if (bits & 0o1) != 0 { 'x' } else { '-' });
    }
    out
}

/// Render byte counts into concise human-readable units (`B`, `K`, `M`, `G`, `T`).
pub fn format_byte_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 100.0 {
        format!("{:.0}{}", val, UNITS[idx])
    } else {
        format!("{:.1}{}", val, UNITS[idx])
    }
}

pub(crate) fn temp_download_path(dest: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let rand = {
        use std::hash::{BuildHasher, Hasher};
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let tmp_name = format!(".{name}.sshm-tmp.{pid}.{seq}.{nanos:08x}{rand:08x}");
    match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

/// Deterministic staging path used for resumable SFTP downloads (`<name>.sshm.part`).
pub fn partial_download_path(dest: &Path) -> PathBuf {
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let part_name = format!("{name}.sshm.part");
    match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(part_name),
        _ => PathBuf::from(part_name),
    }
}

fn local_mtime_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

pub fn sort_entries(entries: &mut [SftpEntry]) {
    entries.sort_by(|a, b| match b.is_dir.cmp(&a.is_dir) {
        CmpOrdering::Equal => a
            .name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name)),
        other => other,
    });
}

/// Native pure-Rust SFTP client backed by `russh-sftp`, supporting optional jump chain ownership
/// or lightweight channel reuse over an existing active tab's `Handle<SshClientHandler>`.
pub struct SftpClient {
    session: SftpSession,
    _chain: Option<ConnectedChain>,
}

impl SftpClient {
    /// Open an SFTP subsystem channel directly on an already-authenticated SSH handle.
    pub async fn from_handle(handle: &Handle<SshClientHandler>) -> Result<Self, AppError> {
        let channel = handle
            .channel_open_session()
            .await
            .map_err(|e| AppError::Message(t!("sftp.open_channel_failed", "e", &e.to_string())))?;
        channel.request_subsystem(true, "sftp").await.map_err(|e| {
            AppError::Message(t!("sftp.request_subsystem_failed", "e", &e.to_string()))
        })?;
        let session = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| AppError::Message(t!("sftp.init_session_failed", "e", &e.to_string())))?;
        session.set_timeout(30);
        Ok(Self {
            session,
            _chain: None,
        })
    }

    /// Open an SFTP subsystem channel from a dedicated `ConnectedChain` and keep the chain alive.
    pub async fn from_chain(chain: ConnectedChain) -> Result<Self, AppError> {
        let mut client = Self::from_handle(&chain.target_handle).await?;
        client._chain = Some(chain);
        Ok(client)
    }

    /// Connect to `node` (honoring jump hosts, auth prompts, and TOFU) and open an SFTP session.
    pub async fn connect_node(
        cfg: &ConfigFile,
        node: &Node,
        known_hosts_path: &Path,
        home: &Path,
        prompter: &dyn InteractionPrompt,
        opts: ConnectOptions,
    ) -> Result<Self, AppError> {
        let chain = establish_connection(cfg, node, known_hosts_path, home, prompter, opts).await?;
        Self::from_chain(chain).await
    }

    pub async fn canonicalize(&self, path: &str) -> Result<String, AppError> {
        self.session.canonicalize(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.parse_path_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })
    }

    pub async fn stat(&self, path: &str) -> Result<FileAttributes, AppError> {
        self.session.metadata(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.read_attrs_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })
    }

    pub async fn is_dir(&self, path: &str) -> bool {
        self.session
            .metadata(path)
            .await
            .is_ok_and(|meta| meta.is_dir())
    }

    pub async fn try_exists(&self, path: &str) -> Result<bool, AppError> {
        self.session.try_exists(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.check_path_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })
    }

    /// Read directory entries (excluding `.` and `..`), sorted with directories first.
    pub async fn list_dir(&self, path: &str) -> Result<Vec<SftpEntry>, AppError> {
        let read_dir = self.session.read_dir(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.read_dir_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })?;
        let mut entries = Vec::new();
        for entry in read_dir {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let meta = entry.metadata();
            let ft = meta.file_type();
            entries.push(SftpEntry {
                name,
                is_dir: ft.is_dir(),
                is_symlink: ft.is_symlink(),
                size: meta.len(),
                permissions: meta.permissions.unwrap_or(0),
                modified: meta.mtime.map(|m| m as u64),
            });
        }
        sort_entries(&mut entries);
        Ok(entries)
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), AppError> {
        self.session.create_dir(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.create_dir_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })
    }

    /// Create remote directory components if they do not already exist.
    pub async fn mkdir_p(&self, path: &str) -> Result<(), AppError> {
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "/" || trimmed == "." {
            return Ok(());
        }
        if self.is_dir(trimmed).await {
            return Ok(());
        }
        let mut cur = if trimmed.starts_with('/') {
            String::from("/")
        } else {
            String::new()
        };
        for comp in trimmed.split('/').filter(|c| !c.is_empty()) {
            cur = if cur.is_empty() {
                comp.to_string()
            } else if cur == "/" {
                format!("/{comp}")
            } else {
                format!("{cur}/{comp}")
            };
            if !self.is_dir(&cur).await {
                if let Err(err) = self.mkdir(&cur).await {
                    if !self.is_dir(&cur).await {
                        return Err(err);
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn remove_file(&self, path: &str) -> Result<(), AppError> {
        self.session.remove_file(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.delete_file_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })
    }

    pub async fn remove_dir(&self, path: &str) -> Result<(), AppError> {
        self.session.remove_dir(path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.delete_dir_failed",
                "path",
                &path,
                "e",
                &e.to_string()
            ))
        })
    }

    /// Recursively remove a remote file or directory tree without async recursion boxing.
    pub async fn remove_recursive(&self, path: &str) -> Result<(), AppError> {
        let meta = self.stat(path).await?;
        if !meta.is_dir() {
            return self.remove_file(path).await;
        }
        let mut stack: Vec<(String, bool)> = vec![(path.to_string(), false)];
        while let Some((cur, expanded)) = stack.pop() {
            if expanded {
                self.remove_dir(&cur).await?;
                continue;
            }
            stack.push((cur.clone(), true));
            for entry in self.list_dir(&cur).await? {
                let name = sanitize_relative_component(&entry.name)?;
                let child = remote_join(&cur, name);
                if entry.is_dir {
                    stack.push((child, false));
                } else {
                    self.remove_file(&child).await?;
                }
            }
        }
        Ok(())
    }

    pub async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), AppError> {
        self.session.rename(old_path, new_path).await.map_err(|e| {
            AppError::Message(t!(
                "sftp.rename_failed",
                "old_path",
                &old_path,
                "new_path",
                &new_path,
                "e",
                &e.to_string()
            ))
        })
    }

    pub async fn chmod(&self, path: &str, mode: u32) -> Result<(), AppError> {
        let attrs = FileAttributes {
            permissions: Some(mode & 0o7777),
            ..Default::default()
        };
        self.session.set_metadata(path, attrs).await.map_err(|e| {
            AppError::Message(t!("sftp.chmod_failed", "path", &path, "e", &e.to_string()))
        })
    }

    pub async fn close(&self) -> Result<(), AppError> {
        self.session
            .close()
            .await
            .map_err(|e| AppError::Message(t!("sftp.close_session_failed", "e", &e.to_string())))
    }

    /// Stream a local file to `remote`, reporting byte progress in 64KB chunks and respecting `cancel`.
    pub async fn upload_file_with_progress(
        &self,
        local: &Path,
        remote: &str,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64, AppError> {
        self.upload_file_with_options(
            local,
            remote,
            TransferOptions::default(),
            cancel,
            on_progress,
        )
        .await
    }

    /// Stream a local file to `remote` with optional resume and unchanged-file skipping.
    pub async fn upload_file_with_options(
        &self,
        local: &Path,
        remote: &str,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64, AppError> {
        let (bytes, _) = self
            .upload_file_inner(local, remote, opts, cancel, on_progress)
            .await?;
        Ok(bytes)
    }

    async fn upload_file_inner(
        &self,
        local: &Path,
        remote: &str,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<(u64, bool), AppError> {
        if !local.is_file() {
            return Err(AppError::Message(t!(
                "sftp.local_file_not_found",
                "path",
                local.display().to_string()
            )));
        }
        if remote.trim().is_empty() {
            return Err(AppError::Message(t!("sftp.remote_path_empty").to_string()));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::Message(t!("sftp.transfer_cancelled")));
        }

        let local_meta = fs::metadata(local)?;
        let total = local_meta.len();
        let remote_meta = self.stat(remote).await.ok().filter(|m| !m.is_dir());

        if opts.skip_unchanged {
            if let Some(rm) = &remote_meta {
                let r_mtime = rm.mtime.map(|m| m as u64);
                let l_mtime = local_mtime_secs(&local_meta);
                let mtime_ok = match (r_mtime, l_mtime) {
                    (Some(rm_s), Some(lm_s)) => rm_s >= lm_s.saturating_sub(2),
                    _ => true,
                };
                if rm.len() == total && mtime_ok {
                    return Ok((0, false));
                }
            }
        }

        let resume_offset = if opts.resume {
            remote_meta
                .as_ref()
                .map(|m| m.len())
                .filter(|&len| len > 0 && len < total)
                .unwrap_or(0)
        } else {
            0
        };

        let mut local_file = fs::File::open(local)?;
        let mut remote_file = if resume_offset > 0 {
            local_file.seek(SeekFrom::Start(resume_offset))?;
            let mut rf = self
                .session
                .open_with_flags(remote, OpenFlags::WRITE | OpenFlags::CREATE)
                .await
                .map_err(|e| {
                    AppError::Message(format!("SFTP open resume write failed ({remote}): {e}"))
                })?;
            rf.seek(SeekFrom::Start(resume_offset)).await.map_err(|e| {
                AppError::Message(format!("SFTP seek resume offset failed ({remote}): {e}"))
            })?;
            rf
        } else {
            self.session.create(remote).await.map_err(|e| {
                AppError::Message(t!(
                    "sftp.open_write_failed",
                    "remote",
                    &remote,
                    "e",
                    &e.to_string()
                ))
            })?
        };

        let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
        let mut sent = resume_offset;
        on_progress(sent, total);
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = remote_file.shutdown().await;
                if !opts.resume {
                    let _ = self.remove_file(remote).await;
                }
                return Err(AppError::Message(t!("sftp.transfer_cancelled")));
            }
            let n = local_file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Err(e) = remote_file.write_all(&buf[..n]).await {
                let _ = remote_file.shutdown().await;
                if !opts.resume {
                    let _ = self.remove_file(remote).await;
                }
                return Err(AppError::Message(t!(
                    "sftp.write_failed",
                    "remote",
                    &remote,
                    "e",
                    &e.to_string()
                )));
            }
            sent += n as u64;
            on_progress(sent, total);
        }
        remote_file.shutdown().await.map_err(|e| {
            AppError::Message(t!(
                "sftp.close_remote_failed",
                "remote",
                &remote,
                "e",
                &e.to_string()
            ))
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = local_meta.permissions().mode() & 0o777;
            if mode != 0 {
                let _ = self.chmod(remote, mode).await;
            }
        }

        Ok((sent.saturating_sub(resume_offset), true))
    }

    /// Stream `remote` to a staging temp file and atomically rename to `local`, reporting progress.
    pub async fn download_file_with_progress(
        &self,
        remote: &str,
        local: &Path,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64, AppError> {
        self.download_file_with_options(
            remote,
            local,
            TransferOptions::default(),
            cancel,
            on_progress,
        )
        .await
    }

    /// Stream `remote` to `local` with optional resume (`.sshm.part`) and unchanged-file skipping.
    pub async fn download_file_with_options(
        &self,
        remote: &str,
        local: &Path,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64, AppError> {
        let (bytes, _) = self
            .download_file_inner(remote, local, opts, cancel, on_progress)
            .await?;
        Ok(bytes)
    }

    async fn download_file_inner(
        &self,
        remote: &str,
        local: &Path,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<(u64, bool), AppError> {
        if remote.trim().is_empty() {
            return Err(AppError::Message(t!("sftp.source_path_empty").to_string()));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::Message(t!("sftp.transfer_cancelled")));
        }

        let meta = self.stat(remote).await?;
        if meta.is_dir() {
            return Err(AppError::Message(t!(
                "sftp.remote_is_dir_download",
                "remote",
                remote
            )));
        }
        let total = meta.len();

        if opts.skip_unchanged {
            if let Ok(local_meta) = fs::metadata(local) {
                if local_meta.is_file() && local_meta.len() == total {
                    let r_mtime = meta.mtime.map(|m| m as u64);
                    let l_mtime = local_mtime_secs(&local_meta);
                    let mtime_ok = match (l_mtime, r_mtime) {
                        (Some(lm_s), Some(rm_s)) => lm_s >= rm_s.saturating_sub(2),
                        _ => true,
                    };
                    if mtime_ok {
                        return Ok((0, false));
                    }
                }
            }
        }

        if let Some(parent) = local.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }

        let tmp_path = if opts.resume {
            partial_download_path(local)
        } else {
            temp_download_path(local)
        };
        let resume_offset = if opts.resume {
            fs::symlink_metadata(&tmp_path)
                .ok()
                .filter(|m| m.file_type().is_file())
                .map(|m| m.len())
                .filter(|&len| len > 0 && len < total)
                .unwrap_or(0)
        } else {
            0
        };

        let mut out_file = if resume_offset > 0 {
            let mut open = fs::OpenOptions::new();
            open.write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.custom_flags(libc::O_NOFOLLOW);
            }
            let mut f = open.open(&tmp_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            f.seek(SeekFrom::Start(resume_offset))?;
            f
        } else {
            // Never follow a pre-existing symlink at the staging path.
            if fs::symlink_metadata(&tmp_path).is_ok() {
                let _ = fs::remove_file(&tmp_path);
            }
            let mut open = fs::OpenOptions::new();
            open.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.custom_flags(libc::O_NOFOLLOW);
                open.mode(0o600);
            }
            open.open(&tmp_path)?
        };
        let mut remote_file = match self.session.open(remote).await {
            Ok(mut f) => {
                if resume_offset > 0 {
                    if let Err(e) = f.seek(SeekFrom::Start(resume_offset)).await {
                        drop(out_file);
                        if !opts.resume {
                            let _ = fs::remove_file(&tmp_path);
                        }
                        return Err(AppError::Message(t!(
                            "sftp.seek_resume_failed",
                            "remote",
                            remote,
                            "e",
                            e.to_string()
                        )));
                    }
                }
                f
            }
            Err(e) => {
                drop(out_file);
                if !opts.resume {
                    let _ = fs::remove_file(&tmp_path);
                }
                return Err(AppError::Message(t!(
                    "sftp.open_read_failed",
                    "remote",
                    &remote,
                    "e",
                    &e.to_string()
                )));
            }
        };

        let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
        let mut received = resume_offset;
        on_progress(received, total);
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(out_file);
                if !opts.resume {
                    let _ = fs::remove_file(&tmp_path);
                }
                return Err(AppError::Message(t!("sftp.transfer_cancelled")));
            }
            match remote_file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = out_file.write_all(&buf[..n]) {
                        drop(out_file);
                        if !opts.resume {
                            let _ = fs::remove_file(&tmp_path);
                        }
                        return Err(e.into());
                    }
                    received += n as u64;
                    on_progress(received, total);
                }
                Err(e) => {
                    drop(out_file);
                    if !opts.resume {
                        let _ = fs::remove_file(&tmp_path);
                    }
                    return Err(AppError::Message(t!(
                        "sftp.read_failed",
                        "remote",
                        &remote,
                        "e",
                        &e.to_string()
                    )));
                }
            }
        }
        out_file.flush()?;
        drop(out_file);
        fs::rename(&tmp_path, local)?;

        #[cfg(unix)]
        if let Some(mode) = meta.permissions.map(|m| m & 0o777).filter(|m| *m != 0) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(local, fs::Permissions::from_mode(mode));
        }

        Ok((received.saturating_sub(resume_offset), true))
    }

    /// Upload a local file or directory (`recursive`) to `remote`, reporting overall progress.
    pub async fn upload_path(
        &self,
        local: &Path,
        remote: &str,
        recursive: bool,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<TransferSummary, AppError> {
        if !local.exists() {
            return Err(AppError::Message(t!(
                "sftp.local_path_not_found",
                "path",
                local.display().to_string()
            )));
        }

        if local.is_file() {
            let target = if remote.ends_with('/') || self.is_dir(remote).await {
                let name = local.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
                    AppError::Message(t!("sftp.cannot_extract_filename").to_string())
                })?;
                remote_join(remote, name)
            } else {
                remote.to_string()
            };
            let display_name = target.clone();
            let bytes = self
                .upload_file_with_progress(local, &target, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: display_name.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files: 1,
                        completed_files: if total > 0 && done >= total { 1 } else { 0 },
                    });
                })
                .await?;
            return Ok(TransferSummary {
                files: 1,
                bytes,
                used_sftp: true,
            });
        }

        if !local.is_dir() {
            return Err(AppError::Message(t!(
                "sftp.unsupported_local_path",
                "path",
                local.display().to_string()
            )));
        }
        if !recursive {
            return Err(AppError::Message(t!(
                "sftp.local_path_is_dir",
                "path",
                local.display().to_string()
            )));
        }

        let remote_root = if remote.ends_with('/') {
            let dir_name = local
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| AppError::Message(t!("sftp.cannot_extract_filename").to_string()))?;
            remote_join(remote, dir_name)
        } else {
            remote.to_string()
        };

        let tree = collect_local_tree(local, &remote_root)?;
        self.mkdir_p(&remote_root).await?;
        for rdir in &tree.dirs {
            if cancel.load(Ordering::Relaxed) {
                return Err(AppError::Message(t!("sftp.transfer_cancelled")));
            }
            self.mkdir_p(rdir).await?;
        }

        let total_files = tree.files.len();
        let mut total_bytes = 0u64;
        for (idx, (lpath, rpath)) in tree.files.iter().enumerate() {
            let label = rpath.clone();
            let written = self
                .upload_file_with_progress(lpath, rpath, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: label.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files,
                        completed_files: idx,
                    });
                })
                .await?;
            total_bytes += written;
            on_progress(TransferProgress {
                current_file: label,
                file_bytes: written,
                file_total: written,
                total_files,
                completed_files: idx + 1,
            });
        }

        Ok(TransferSummary {
            files: total_files,
            bytes: total_bytes,
            used_sftp: true,
        })
    }

    /// Download a remote file or directory (`recursive`) to `local`, blocking unsafe filenames.
    pub async fn download_path(
        &self,
        remote: &str,
        local: &Path,
        recursive: bool,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<TransferSummary, AppError> {
        let meta = self.stat(remote).await?;
        if !meta.is_dir() {
            let target = if local.is_dir() {
                local.join(remote_basename(remote)?)
            } else {
                local.to_path_buf()
            };
            let display_name = remote.to_string();
            let bytes = self
                .download_file_with_progress(remote, &target, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: display_name.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files: 1,
                        completed_files: if total > 0 && done >= total { 1 } else { 0 },
                    });
                })
                .await?;
            return Ok(TransferSummary {
                files: 1,
                bytes,
                used_sftp: true,
            });
        }

        if !recursive {
            return Err(AppError::Message(t!(
                "sftp.remote_path_is_dir",
                "remote",
                remote
            )));
        }

        let local_root = if local.exists() && local.is_dir() && remote != "/" {
            local.join(remote_basename(remote)?)
        } else {
            local.to_path_buf()
        };

        let mut dirs_queue = vec![(remote.to_string(), local_root.clone())];
        let mut files_to_download: Vec<(String, PathBuf)> = Vec::new();
        fs::create_dir_all(&local_root)?;

        while let Some((rdir, ldir)) = dirs_queue.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err(AppError::Message(t!("sftp.transfer_cancelled")));
            }
            fs::create_dir_all(&ldir)?;
            for entry in self.list_dir(&rdir).await? {
                let safe_name = sanitize_relative_component(&entry.name)?;
                let child_remote = remote_join(&rdir, safe_name);
                let child_local = ldir.join(safe_name);
                if entry.is_dir {
                    dirs_queue.push((child_remote, child_local));
                } else if !entry.is_symlink {
                    files_to_download.push((child_remote, child_local));
                }
            }
        }

        let total_files = files_to_download.len();
        let mut total_bytes = 0u64;
        for (idx, (rpath, lpath)) in files_to_download.iter().enumerate() {
            let label = rpath.clone();
            let written = self
                .download_file_with_progress(rpath, lpath, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: label.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files,
                        completed_files: idx,
                    });
                })
                .await?;
            total_bytes += written;
            on_progress(TransferProgress {
                current_file: label,
                file_bytes: written,
                file_total: written,
                total_files,
                completed_files: idx + 1,
            });
        }

        Ok(TransferSummary {
            files: total_files,
            bytes: total_bytes,
            used_sftp: true,
        })
    }

    /// Upload a file or recursive directory with configurable resume / unchanged skipping.
    pub async fn upload_path_with_options(
        &self,
        local: &Path,
        remote: &str,
        recursive: bool,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<TransferSummary, AppError> {
        if !opts.resume && !opts.skip_unchanged {
            return self
                .upload_path(local, remote, recursive, cancel, on_progress)
                .await;
        }
        if !local.exists() {
            return Err(AppError::Message(t!(
                "sftp.local_path_not_found",
                "path",
                local.display().to_string()
            )));
        }
        if local.is_file() {
            let target = if remote.ends_with('/') || self.is_dir(remote).await {
                let name = local.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
                    AppError::Message(t!("sftp.cannot_extract_filename").to_string())
                })?;
                remote_join(remote, name)
            } else {
                remote.to_string()
            };
            let display_name = target.clone();
            let (bytes, transferred) = self
                .upload_file_inner(local, &target, opts, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: display_name.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files: 1,
                        completed_files: if total > 0 && done >= total { 1 } else { 0 },
                    });
                })
                .await?;
            return Ok(TransferSummary {
                files: usize::from(transferred),
                bytes,
                used_sftp: true,
            });
        }
        if !local.is_dir() {
            return Err(AppError::Message(t!(
                "sftp.unsupported_local_path",
                "path",
                local.display().to_string()
            )));
        }
        if !recursive {
            return Err(AppError::Message(t!(
                "sftp.local_path_is_dir",
                "path",
                local.display().to_string()
            )));
        }
        let remote_root = if remote.ends_with('/') {
            let dir_name = local
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| AppError::Message(t!("sftp.cannot_extract_filename").to_string()))?;
            remote_join(remote, dir_name)
        } else {
            remote.to_string()
        };
        let sync = self
            .sync_upload_dir_opts(local, &remote_root, opts, cancel, on_progress)
            .await?;
        Ok(TransferSummary {
            files: sync.transferred_files,
            bytes: sync.bytes,
            used_sftp: true,
        })
    }

    /// Download a file or recursive directory with configurable resume / unchanged skipping.
    pub async fn download_path_with_options(
        &self,
        remote: &str,
        local: &Path,
        recursive: bool,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<TransferSummary, AppError> {
        if !opts.resume && !opts.skip_unchanged {
            return self
                .download_path(remote, local, recursive, cancel, on_progress)
                .await;
        }
        let meta = self.stat(remote).await?;
        if !meta.is_dir() {
            let target = if local.is_dir() {
                local.join(remote_basename(remote)?)
            } else {
                local.to_path_buf()
            };
            let display_name = remote.to_string();
            let (bytes, transferred) = self
                .download_file_inner(remote, &target, opts, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: display_name.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files: 1,
                        completed_files: if total > 0 && done >= total { 1 } else { 0 },
                    });
                })
                .await?;
            return Ok(TransferSummary {
                files: usize::from(transferred),
                bytes,
                used_sftp: true,
            });
        }
        if !recursive {
            return Err(AppError::Message(t!(
                "sftp.remote_path_is_dir",
                "remote",
                remote
            )));
        }
        let local_root = if local.exists() && local.is_dir() && remote != "/" {
            local.join(remote_basename(remote)?)
        } else {
            local.to_path_buf()
        };
        let sync = self
            .sync_download_dir_opts(remote, &local_root, opts, cancel, on_progress)
            .await?;
        Ok(TransferSummary {
            files: sync.transferred_files,
            bytes: sync.bytes,
            used_sftp: true,
        })
    }

    /// Incrementally sync `local_dir` contents into `remote_dir` by size and mtime.
    pub async fn sync_upload_dir(
        &self,
        local_dir: &Path,
        remote_dir: &str,
        resume: bool,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<SyncSummary, AppError> {
        let opts = TransferOptions {
            resume,
            skip_unchanged: true,
        };
        self.sync_upload_dir_opts(local_dir, remote_dir, opts, cancel, on_progress)
            .await
    }

    async fn sync_upload_dir_opts(
        &self,
        local_dir: &Path,
        remote_dir: &str,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<SyncSummary, AppError> {
        let tree = collect_local_tree(local_dir, remote_dir)?;
        self.mkdir_p(remote_dir).await?;
        for rdir in &tree.dirs {
            if cancel.load(Ordering::Relaxed) {
                return Err(AppError::Message(t!("sftp.transfer_cancelled")));
            }
            self.mkdir_p(rdir).await?;
        }

        let total_files = tree.files.len();
        let mut summary = SyncSummary::default();
        for (idx, (lpath, rpath)) in tree.files.iter().enumerate() {
            let label = rpath.clone();
            let (bytes, transferred) = self
                .upload_file_inner(lpath, rpath, opts, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: label.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files,
                        completed_files: idx,
                    });
                })
                .await?;
            if transferred {
                summary.transferred_files += 1;
                summary.bytes += bytes;
            } else {
                summary.skipped_files += 1;
            }
            on_progress(TransferProgress {
                current_file: label,
                file_bytes: bytes,
                file_total: bytes,
                total_files,
                completed_files: idx + 1,
            });
        }
        Ok(summary)
    }

    /// Incrementally sync `remote_dir` contents into `local_dir` by size and mtime.
    pub async fn sync_download_dir(
        &self,
        remote_dir: &str,
        local_dir: &Path,
        resume: bool,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<SyncSummary, AppError> {
        let opts = TransferOptions {
            resume,
            skip_unchanged: true,
        };
        self.sync_download_dir_opts(remote_dir, local_dir, opts, cancel, on_progress)
            .await
    }

    async fn sync_download_dir_opts(
        &self,
        remote_dir: &str,
        local_dir: &Path,
        opts: TransferOptions,
        cancel: &AtomicBool,
        on_progress: &mut (dyn FnMut(TransferProgress) + Send),
    ) -> Result<SyncSummary, AppError> {
        let mut dirs_queue = vec![(remote_dir.to_string(), local_dir.to_path_buf())];
        let mut files_to_download: Vec<(String, PathBuf)> = Vec::new();
        fs::create_dir_all(local_dir)?;

        while let Some((rdir, ldir)) = dirs_queue.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err(AppError::Message(t!("sftp.transfer_cancelled")));
            }
            fs::create_dir_all(&ldir)?;
            for entry in self.list_dir(&rdir).await? {
                let safe_name = sanitize_relative_component(&entry.name)?;
                let child_remote = remote_join(&rdir, safe_name);
                let child_local = ldir.join(safe_name);
                if entry.is_dir {
                    dirs_queue.push((child_remote, child_local));
                } else if !entry.is_symlink {
                    files_to_download.push((child_remote, child_local));
                }
            }
        }

        let total_files = files_to_download.len();
        let mut summary = SyncSummary::default();
        for (idx, (rpath, lpath)) in files_to_download.iter().enumerate() {
            let label = rpath.clone();
            let (bytes, transferred) = self
                .download_file_inner(rpath, lpath, opts, cancel, &mut |done, total| {
                    on_progress(TransferProgress {
                        current_file: label.clone(),
                        file_bytes: done,
                        file_total: total,
                        total_files,
                        completed_files: idx,
                    });
                })
                .await?;
            if transferred {
                summary.transferred_files += 1;
                summary.bytes += bytes;
            } else {
                summary.skipped_files += 1;
            }
            on_progress(TransferProgress {
                current_file: label,
                file_bytes: bytes,
                file_total: bytes,
                total_files,
                completed_files: idx + 1,
            });
        }
        Ok(summary)
    }
}

struct LocalTreeWalk {
    dirs: Vec<String>,
    files: Vec<(PathBuf, String)>,
}

fn collect_local_tree(local_root: &Path, remote_root: &str) -> Result<LocalTreeWalk, AppError> {
    let mut stack = vec![(local_root.to_path_buf(), remote_root.to_string())];
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    while let Some((ldir, rdir)) = stack.pop() {
        for entry in fs::read_dir(&ldir)? {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let remote_child = remote_join(&rdir, &name);
            if file_type.is_dir() {
                dirs.push(remote_child.clone());
                stack.push((path, remote_child));
            } else if file_type.is_file() {
                files.push((path, remote_child));
            }
        }
    }
    Ok(LocalTreeWalk { dirs, files })
}
