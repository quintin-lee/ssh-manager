use async_trait::async_trait;
use russh::server::{self, Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use ssh_key::private::Ed25519Keypair;
use ssh_key::{PrivateKey, PublicKey};
use ssh_manager::config::model::{AuthType, ConfigFile, Node};
use ssh_manager::error::AppError;
use ssh_manager::ssh::{
    connect_node_with_options, download_file_from_node, download_path_from_node,
    establish_connection, exec_node_command_with_options, exec_nodes_parallel,
    execute_sftp_shell_cmd, parse_dynamic_forward, parse_local_forward, parse_remote_forward,
    parse_sftp_command, partial_download_path, sanitize_relative_component, shell_single_quote,
    start_forwards, start_remote_forward, stop_remote_forward, upload_file_to_node,
    upload_path_to_node, upload_path_to_nodes_parallel, ConnectOptions, ExecIo, InteractionPrompt,
    SessionIo, SftpClient, SftpShellCmd, SftpShellState, TransferOptions,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn init_i18n() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = ssh_manager::i18n::I18n::init("en-US");
    });
}
use tokio::net::TcpListener;

#[derive(Clone)]
enum MockAuthMode {
    Password(String),
    PublicKey(PublicKey),
    KeyboardInteractive2FA {
        expected_pass: String,
        expected_otp: String,
    },
}

#[derive(Clone)]
struct MockSshServer {
    auth_mode: MockAuthMode,
    allow_direct_tcpip: bool,
    sftp_root: Option<PathBuf>,
    kbi_stage: Arc<Mutex<HashMap<usize, u8>>>,
    next_id: Arc<Mutex<usize>>,
    uploaded_files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl MockSshServer {
    fn with_sftp(
        auth_mode: MockAuthMode,
        allow_direct_tcpip: bool,
        sftp_root: Option<PathBuf>,
    ) -> Self {
        Self {
            auth_mode,
            allow_direct_tcpip,
            sftp_root,
            kbi_stage: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(Mutex::new(1)),
            uploaded_files: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

type PendingUploads = Arc<Mutex<HashMap<ChannelId, (String, Vec<u8>)>>>;

#[derive(Clone)]
struct MockServerHandler {
    id: usize,
    auth_mode: MockAuthMode,
    allow_direct_tcpip: bool,
    sftp_root: Option<PathBuf>,
    sftp_channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    kbi_stage: Arc<Mutex<HashMap<usize, u8>>>,
    session_channels: Arc<Mutex<std::collections::HashSet<ChannelId>>>,
    uploaded_files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    exec_uploads: PendingUploads,
    reverse_listeners: Arc<Mutex<HashMap<(String, u16), tokio::task::AbortHandle>>>,
}

impl server::Server for MockSshServer {
    type Handler = MockServerHandler;

    fn new_client(&mut self, _peer: Option<SocketAddr>) -> Self::Handler {
        let mut guard = self.next_id.lock().unwrap();
        let id = *guard;
        *guard += 1;
        MockServerHandler {
            id,
            auth_mode: self.auth_mode.clone(),
            allow_direct_tcpip: self.allow_direct_tcpip,
            sftp_root: self.sftp_root.clone(),
            sftp_channels: Arc::new(Mutex::new(HashMap::new())),
            kbi_stage: Arc::clone(&self.kbi_stage),
            session_channels: Arc::new(Mutex::new(std::collections::HashSet::new())),
            uploaded_files: Arc::clone(&self.uploaded_files),
            exec_uploads: Arc::new(Mutex::new(HashMap::new())),
            reverse_listeners: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl server::Handler for MockServerHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth, Self::Error> {
        match &self.auth_mode {
            MockAuthMode::Password(expected) if password == expected => Ok(Auth::Accept),
            _ => Ok(Auth::Reject {
                proceed_with_methods: None,
            }),
        }
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        public_key: &PublicKey,
    ) -> Result<Auth, Self::Error> {
        match &self.auth_mode {
            MockAuthMode::PublicKey(expected) if expected == public_key => Ok(Auth::Accept),
            _ => Ok(Auth::Reject {
                proceed_with_methods: None,
            }),
        }
    }

    async fn auth_keyboard_interactive(
        &mut self,
        _user: &str,
        _submethods: &str,
        response: Option<server::Response<'async_trait>>,
    ) -> Result<Auth, Self::Error> {
        let MockAuthMode::KeyboardInteractive2FA {
            expected_pass,
            expected_otp,
        } = &self.auth_mode
        else {
            return Ok(Auth::Reject {
                proceed_with_methods: None,
            });
        };

        let stage = *self.kbi_stage.lock().unwrap().get(&self.id).unwrap_or(&0);
        match (stage, response) {
            (0, None) => {
                self.kbi_stage.lock().unwrap().insert(self.id, 1);
                Ok(Auth::Partial {
                    name: Cow::Borrowed("Auth"),
                    instructions: Cow::Borrowed(""),
                    prompts: Cow::Owned(vec![(Cow::Borrowed("Password: "), false)]),
                })
            }
            (1, Some(mut resp)) => {
                let first = resp.next().unwrap_or_default();
                if first.as_ref() != expected_pass.as_bytes() {
                    return Ok(Auth::Reject {
                        proceed_with_methods: None,
                    });
                }
                self.kbi_stage.lock().unwrap().insert(self.id, 2);
                Ok(Auth::Partial {
                    name: Cow::Borrowed("2FA"),
                    instructions: Cow::Borrowed("Enter OTP"),
                    prompts: Cow::Owned(vec![(Cow::Borrowed("Verification code: "), true)]),
                })
            }
            (2, Some(mut resp)) => {
                let otp = resp.next().unwrap_or_default();
                if otp.as_ref() == expected_otp.as_bytes() {
                    Ok(Auth::Accept)
                } else {
                    Ok(Auth::Reject {
                        proceed_with_methods: None,
                    })
                }
            }
            _ => Ok(Auth::Reject {
                proceed_with_methods: None,
            }),
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.session_channels.lock().unwrap().insert(channel.id());
        if self.sftp_root.is_some() {
            self.sftp_channels
                .lock()
                .unwrap()
                .insert(channel.id(), channel);
        }
        Ok(true)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            if let (Some(root), Some(ch)) = (
                self.sftp_root.clone(),
                self.sftp_channels.lock().unwrap().remove(&channel),
            ) {
                self.session_channels.lock().unwrap().remove(&channel);
                session.channel_success(channel)?;
                tokio::spawn(async move {
                    russh_sftp::server::run(ch.into_stream(), MockSftpHandler::new(root)).await;
                });
                return Ok(());
            }
        }
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let cmd = String::from_utf8_lossy(data);
        // The exec upload script is prefixed with `umask 077;` — tolerate it so the
        // recorded target matches what the later `cat <quoted>` download looks up.
        let upload_cmd = cmd.strip_prefix("umask 077; ").unwrap_or(cmd.as_ref());
        if let Some(rest) = upload_cmd.strip_prefix("target=") {
            if let Some((target, _)) = rest.split_once("; tmp=") {
                self.exec_uploads
                    .lock()
                    .unwrap()
                    .insert(channel, (target.to_string(), Vec::new()));
                return Ok(());
            }
        }
        if let Some(target) = cmd.strip_prefix("cat > ") {
            self.exec_uploads
                .lock()
                .unwrap()
                .insert(channel, (target.to_string(), Vec::new()));
            return Ok(());
        } else if let Some(target) = cmd.strip_prefix("cat ") {
            let stored = self.uploaded_files.lock().unwrap().get(target).cloned();
            if let Some(bytes) = stored {
                session.data(channel, bytes.into())?;
                session.exit_status_request(channel, 0)?;
            } else {
                session.extended_data(channel, 1, b"No such remote file\n".to_vec().into())?;
                session.exit_status_request(channel, 1)?;
            }
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        } else if cmd == "uname -a" {
            session.data(channel, b"Linux mock-host\n".to_vec().into())?;
            session.extended_data(channel, 1, b"warn: mock\n".to_vec().into())?;
            session.exit_status_request(channel, 0)?;
        } else if let Some(code_str) = cmd.strip_prefix("exit ") {
            let code = code_str.trim().parse::<u32>().unwrap_or(1);
            session.extended_data(channel, 1, b"failing\n".to_vec().into())?;
            session.exit_status_request(channel, code)?;
        } else {
            let mut reply = b"EXEC:".to_vec();
            reply.extend_from_slice(data);
            session.data(channel, reply.into())?;
            session.exit_status_request(channel, 0)?;
        }
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some((key, bytes)) = self.exec_uploads.lock().unwrap().remove(&channel) {
            self.uploaded_files.lock().unwrap().insert(key, bytes);
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some((_, buf)) = self.exec_uploads.lock().unwrap().get_mut(&channel) {
            buf.extend_from_slice(data);
            return Ok(());
        }
        if !self.session_channels.lock().unwrap().contains(&channel) {
            return Ok(());
        }
        if data == b"exit\n" || data == b"exit" || data.ends_with(b"exit\n") {
            let prefix = data.strip_suffix(b"exit\n").unwrap_or(&[]);
            if !prefix.is_empty() {
                let mut reply = b"ECHO:".to_vec();
                reply.extend_from_slice(prefix);
                session.data(channel, reply.into())?;
            }
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
        } else {
            let mut reply = b"ECHO:".to_vec();
            reply.extend_from_slice(data);
            session.data(channel, reply.into())?;
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        if !self.allow_direct_tcpip {
            return Ok(false);
        }
        let target_addr = format!("{host_to_connect}:{port_to_connect}");
        let Ok(mut tcp) = tokio::net::TcpStream::connect(&target_addr).await else {
            return Ok(false);
        };
        tokio::spawn(async move {
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
        });
        Ok(true)
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        let bind_ip = if address.trim().is_empty() || address == "localhost" {
            "127.0.0.1"
        } else {
            address
        };
        let Ok(listener) = TcpListener::bind((bind_ip, *port as u16)).await else {
            return Ok(false);
        };
        let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        if *port == 0 {
            *port = u32::from(bound_port);
        }
        let srv_handle = session.handle();
        let conn_addr = address.to_string();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut tcp, peer)) = listener.accept().await else {
                    break;
                };
                let sh = srv_handle.clone();
                let addr_c = conn_addr.clone();
                tokio::spawn(async move {
                    if let Ok(ch) = sh
                        .channel_open_forwarded_tcpip(
                            addr_c,
                            u32::from(bound_port),
                            peer.ip().to_string(),
                            u32::from(peer.port()),
                        )
                        .await
                    {
                        let mut stream = ch.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                    }
                });
            }
        });
        self.reverse_listeners
            .lock()
            .unwrap()
            .insert((address.to_string(), bound_port), task.abort_handle());
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        let p = port as u16;
        if let Some(abort) = self
            .reverse_listeners
            .lock()
            .unwrap()
            .remove(&(address.to_string(), p))
        {
            abort.abort();
        }
        Ok(true)
    }
}

async fn spawn_mock_server(seed: u8, mode: MockAuthMode, allow_tcpip: bool) -> SocketAddr {
    spawn_mock_server_with_sftp(seed, mode, allow_tcpip, None).await
}

async fn spawn_mock_server_with_sftp(
    seed: u8,
    mode: MockAuthMode,
    allow_tcpip: bool,
    sftp_root: Option<PathBuf>,
) -> SocketAddr {
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
    let cfg = Arc::new(server::Config {
        inactivity_timeout: Some(Duration::from_secs(10)),
        auth_rejection_time: Duration::from_millis(50),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        keys: vec![key],
        ..Default::default()
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut srv = MockSshServer::with_sftp(mode, allow_tcpip, sftp_root);
    tokio::spawn(async move {
        let _ = srv.run_on_socket(cfg, &listener).await;
    });
    addr
}

enum OpenSftpHandle {
    File { file: fs::File, path: PathBuf },
    Dir { path: PathBuf, done: bool },
}

struct MockSftpHandler {
    root: PathBuf,
    next_handle: u64,
    handles: HashMap<String, OpenSftpHandle>,
}

impl MockSftpHandler {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            next_handle: 1,
            handles: HashMap::new(),
        }
    }

    fn resolve_path(&self, raw: &str) -> Result<PathBuf, StatusCode> {
        if raw.is_empty() || raw == "." || raw == "/" || raw == "~" {
            return Ok(self.root.clone());
        }
        let trimmed = raw.trim_start_matches('/');
        let mut rel = PathBuf::new();
        for comp in trimmed.split('/').filter(|c| !c.is_empty() && *c != ".") {
            if comp == ".." {
                rel.pop();
            } else {
                rel.push(comp);
            }
        }
        Ok(self.root.join(rel))
    }

    fn to_virtual_path(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(rel) if rel.as_os_str().is_empty() => "/".to_string(),
            Ok(rel) => format!("/{}", rel.to_string_lossy().replace('\\', "/")),
            Err(_) => "/".to_string(),
        }
    }

    fn attrs_from_meta(meta: &fs::Metadata) -> FileAttributes {
        FileAttributes::from(meta)
    }

    fn alloc_handle(&mut self) -> String {
        let h = format!("h-{}", self.next_handle);
        self.next_handle += 1;
        h
    }
}

fn io_err_to_status(err: std::io::Error) -> StatusCode {
    match err.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

impl russh_sftp::server::Handler for MockSftpHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        let vpath = self.to_virtual_path(&resolved);
        Ok(Name {
            id,
            files: vec![File::new(vpath, FileAttributes::dummy())],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        let meta = fs::metadata(resolved).map_err(io_err_to_status)?;
        Ok(Attrs {
            id,
            attrs: Self::attrs_from_meta(&meta),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        let meta = fs::symlink_metadata(resolved).map_err(io_err_to_status)?;
        Ok(Attrs {
            id,
            attrs: Self::attrs_from_meta(&meta),
        })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let entry = self.handles.get(&handle).ok_or(StatusCode::BadMessage)?;
        let path = match entry {
            OpenSftpHandle::File { path, .. } | OpenSftpHandle::Dir { path, .. } => path,
        };
        let meta = fs::metadata(path).map_err(io_err_to_status)?;
        Ok(Attrs {
            id,
            attrs: Self::attrs_from_meta(&meta),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        #[cfg(unix)]
        if let Some(perms) = attrs.permissions {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&resolved, fs::Permissions::from_mode(perms & 0o777));
        }
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        if !resolved.is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        let handle = self.alloc_handle();
        self.handles.insert(
            handle.clone(),
            OpenSftpHandle::Dir {
                path: resolved,
                done: false,
            },
        );
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let Some(OpenSftpHandle::Dir { path, done }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::BadMessage);
        };
        if *done {
            return Err(StatusCode::Eof);
        }
        *done = true;
        let mut files = Vec::new();
        for item in fs::read_dir(&*path).map_err(io_err_to_status)? {
            let entry = item.map_err(io_err_to_status)?;
            let name = entry.file_name().to_string_lossy().to_string();
            let meta = entry.metadata().map_err(io_err_to_status)?;
            files.push(File::new(name, Self::attrs_from_meta(&meta)));
        }
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let resolved = self.resolve_path(&filename)?;
        let mut opts = fs::OpenOptions::new();
        opts.read(pflags.contains(OpenFlags::READ) || !pflags.contains(OpenFlags::WRITE))
            .write(pflags.contains(OpenFlags::WRITE))
            .create(pflags.contains(OpenFlags::CREATE))
            .truncate(pflags.contains(OpenFlags::TRUNCATE))
            .append(pflags.contains(OpenFlags::APPEND));
        let file = opts.open(&resolved).map_err(io_err_to_status)?;
        let handle = self.alloc_handle();
        self.handles.insert(
            handle.clone(),
            OpenSftpHandle::File {
                file,
                path: resolved,
            },
        );
        Ok(Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let Some(OpenSftpHandle::File { file, .. }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::BadMessage);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(io_err_to_status)?;
        let mut buf = vec![0u8; (len as usize).min(256 * 1024)];
        let n = file.read(&mut buf).map_err(io_err_to_status)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let Some(OpenSftpHandle::File { file, .. }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::BadMessage);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(io_err_to_status)?;
        file.write_all(&data).map_err(io_err_to_status)?;
        file.flush().map_err(io_err_to_status)?;
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        fs::create_dir(resolved).map_err(io_err_to_status)?;
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let resolved = self.resolve_path(&filename)?;
        fs::remove_file(resolved).map_err(io_err_to_status)?;
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let resolved = self.resolve_path(&path)?;
        fs::remove_dir(resolved).map_err(io_err_to_status)?;
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        let old_res = self.resolve_path(&oldpath)?;
        let new_res = self.resolve_path(&newpath)?;
        fs::rename(old_res, new_res).map_err(io_err_to_status)?;
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        })
    }
}

struct ScriptedPrompter {
    answer: String,
    calls: Mutex<Vec<String>>,
}

impl ScriptedPrompter {
    fn new(answer: &str) -> Self {
        Self {
            answer: answer.to_string(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl InteractionPrompt for ScriptedPrompter {
    fn prompt_secret(&self, prompt: &str) -> Result<String, AppError> {
        self.calls.lock().unwrap().push(prompt.to_string());
        Ok(self.answer.clone())
    }

    fn prompt_text(&self, prompt: &str) -> Result<String, AppError> {
        self.calls.lock().unwrap().push(prompt.to_string());
        Ok(self.answer.clone())
    }
}

fn make_node(name: &str, addr: SocketAddr, auth_type: AuthType, pass: &str) -> Node {
    Node {
        name: name.to_string(),
        group: "Test".to_string(),
        host: addr.ip().to_string(),
        port: addr.port(),
        user: "alice".to_string(),
        auth_type,
        pass: pass.to_string(),
        keypath: String::new(),
        tags: String::new(),
        jump: None,
        probe: None,
        keepalive_secs: None,
        forwards: Vec::new(),
    }
}

type CapturedBytes = Arc<Mutex<Vec<u8>>>;

fn spawn_input_pipe(input: &[u8]) -> tokio::io::DuplexStream {
    let (mut in_w, in_r) = tokio::io::duplex(4096);
    let bytes = input.to_vec();
    tokio::spawn(async move {
        let _ = in_w.write_all(&bytes).await;
        let _ = in_w.shutdown().await;
    });
    in_r
}

fn spawn_capture_pipe() -> (tokio::io::DuplexStream, CapturedBytes) {
    let (out_w, mut out_r) = tokio::io::duplex(4096);
    let captured = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured);
    tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        while let Ok(n) = out_r.read(&mut buf).await {
            if n == 0 {
                break;
            }
            cap_clone.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    (out_w, captured)
}

fn piped_io(input: &[u8]) -> (SessionIo, CapturedBytes) {
    let in_r = spawn_input_pipe(input);
    let (out_w, captured) = spawn_capture_pipe();
    (
        SessionIo::Piped {
            stdin: Box::new(in_r),
            stdout: Box::new(out_w),
            cols: 80,
            rows: 24,
        },
        captured,
    )
}

fn piped_exec_io(input: &[u8]) -> (ExecIo, CapturedBytes, CapturedBytes) {
    let in_r = spawn_input_pipe(input);
    let (out_w, stdout_cap) = spawn_capture_pipe();
    let (err_w, stderr_cap) = spawn_capture_pipe();
    (
        ExecIo::Piped {
            stdin: Box::new(in_r),
            stdout: Box::new(out_w),
            stderr: Box::new(err_w),
        },
        stdout_cap,
        stderr_cap,
    )
}

#[tokio::test]
async fn test_password_auth_with_special_chars_succeeds() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let pw = r#"p$ss[1]"2\"#;
    let addr = spawn_mock_server(1, MockAuthMode::Password(pw.to_string()), false).await;

    let node = make_node("srv", addr, AuthType::Pass, pw);
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let (io, out) = piped_io(b"hello\nexit\n");
    let code = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &ScriptedPrompter::new(""),
        io,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let text = String::from_utf8_lossy(&out.lock().unwrap()).to_string();
    assert!(text.contains("ECHO:hello"));
}

#[tokio::test]
async fn test_wrong_password_returns_exit_code_2() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let addr = spawn_mock_server(2, MockAuthMode::Password("good".to_string()), false).await;

    let node = make_node("srv", addr, AuthType::Pass, "bad");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let (io, _) = piped_io(b"");
    let err = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &ScriptedPrompter::new(""),
        io,
        ConnectOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.exit_code(), 2);
}

#[tokio::test]
async fn test_public_key_with_passphrase_succeeds() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let key_path = tmp.path().join("id_ed25519");

    let client_key = PrivateKey::from(Ed25519Keypair::from_seed(&[9u8; 32]));
    let pubkey = client_key.public_key().clone();
    let encrypted = client_key
        .encrypt(&mut ssh_key::rand_core::OsRng, "my-phrase")
        .unwrap();
    fs::write(
        &key_path,
        encrypted.to_openssh(ssh_key::LineEnding::LF).unwrap(),
    )
    .unwrap();

    let addr = spawn_mock_server(3, MockAuthMode::PublicKey(pubkey), false).await;
    let mut node = make_node("srv-key", addr, AuthType::Key, "my-phrase");
    node.keypath = key_path.to_str().unwrap().to_string();
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let (io, out) = piped_io(b"keyok\nexit\n");
    let code = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &ScriptedPrompter::new(""),
        io,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("ECHO:keyok"));
}

#[tokio::test]
async fn test_invalid_key_file_does_not_prompt_for_passphrase() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let key_path = tmp.path().join("id_invalid");
    fs::write(&key_path, "not a private key").unwrap();

    let addr = spawn_mock_server(28, MockAuthMode::Password("pw".to_string()), false).await;
    let mut node = make_node("srv-bad-key", addr, AuthType::Key, "");
    node.keypath = key_path.to_str().unwrap().to_string();
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("");
    let (io, _out) = piped_io(b"");
    let err = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &prompter,
        io,
        ConnectOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert!(
        prompter.calls.lock().unwrap().is_empty(),
        "invalid key file must not trigger passphrase prompt"
    );
}

#[tokio::test]
async fn test_keyboard_interactive_and_2fa_prompt_succeeds() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let addr = spawn_mock_server(
        4,
        MockAuthMode::KeyboardInteractive2FA {
            expected_pass: "first-pw".to_string(),
            expected_otp: "654321".to_string(),
        },
        false,
    )
    .await;

    let node = make_node("srv-2fa", addr, AuthType::Pass, "first-pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("654321");
    let (io, out) = piped_io(b"otp\nexit\n");
    let code = tokio::time::timeout(
        Duration::from_secs(3),
        connect_node_with_options(
            &cfg,
            &node,
            &known,
            &prompter,
            io,
            ConnectOptions::default(),
        ),
    )
    .await
    .expect("2FA test timed out")
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(prompter.calls.lock().unwrap().len(), 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("ECHO:otp"));
}

#[tokio::test]
async fn test_known_hosts_accept_new_and_mismatch_returns_5() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");

    let addr = spawn_mock_server(5, MockAuthMode::Password("pw".to_string()), false).await;
    let node = make_node("srv-kh", addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let (io1, _) = piped_io(b"exit\n");
    let code = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &ScriptedPrompter::new(""),
        io1,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    let recorded_before = fs::read_to_string(&known).unwrap();
    assert!(!recorded_before.trim().is_empty());

    // Start a second server with a different host key at the exact same known_hosts entry
    let addr2 = spawn_mock_server(6, MockAuthMode::Password("pw".to_string()), false).await;
    // Rewrite known_hosts port from addr.port() to addr2.port() to simulate key mismatch at same host:port
    let rewritten = recorded_before.replace(&addr.port().to_string(), &addr2.port().to_string());
    fs::write(&known, &rewritten).unwrap();

    let node2 = make_node("srv-kh", addr2, AuthType::Pass, "pw");
    let cfg2 = ConfigFile {
        lang: None,
        nodes: vec![node2.clone()],
    };
    let (io2, _) = piped_io(b"");
    let err = connect_node_with_options(
        &cfg2,
        &node2,
        &known,
        &ScriptedPrompter::new(""),
        io2,
        ConnectOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.exit_code(), 5);
    assert_eq!(fs::read_to_string(&known).unwrap(), rewritten);
}

#[tokio::test]
async fn test_jump_host_direct_tcpip_forwarding() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");

    let bastion_addr =
        spawn_mock_server(7, MockAuthMode::Password("jump-pw".to_string()), true).await;
    let target_addr =
        spawn_mock_server(8, MockAuthMode::Password("app-pw".to_string()), false).await;

    let bastion = make_node("bastion", bastion_addr, AuthType::Pass, "jump-pw");
    let mut target = make_node("app", target_addr, AuthType::Pass, "app-pw");
    target.jump = Some("bastion".to_string());

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![bastion, target.clone()],
    };
    let (io, out) = piped_io(b"viajump\nexit\n");
    let code = connect_node_with_options(
        &cfg,
        &target,
        &known,
        &ScriptedPrompter::new(""),
        io,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("ECHO:viajump"));
}

#[tokio::test]
async fn test_connection_refused_returns_3_and_timeout_returns_1() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");

    // Bind then drop immediately to guarantee an unused refused port
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let refused_addr = l.local_addr().unwrap();
    drop(l);

    let refused_node = make_node("refused", refused_addr, AuthType::Pass, "pw");
    let cfg1 = ConfigFile {
        lang: None,
        nodes: vec![refused_node.clone()],
    };
    let (io1, _) = piped_io(b"");
    let err_refused = connect_node_with_options(
        &cfg1,
        &refused_node,
        &known,
        &ScriptedPrompter::new(""),
        io1,
        ConnectOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err_refused.exit_code(), 3);

    // Silent listener that accepts TCP but never sends SSH banner -> triggers connect timeout
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_addr = silent.local_addr().unwrap();
    let _accept_task = tokio::spawn(async move {
        let (_sock, _) = silent.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let timeout_node = make_node("slow", silent_addr, AuthType::Pass, "pw");
    let cfg2 = ConfigFile {
        lang: None,
        nodes: vec![timeout_node.clone()],
    };
    let (io2, _) = piped_io(b"");
    let err_timeout = connect_node_with_options(
        &cfg2,
        &timeout_node,
        &known,
        &ScriptedPrompter::new(""),
        io2,
        ConnectOptions {
            connect_timeout: Duration::from_millis(150),
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 2,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err_timeout.exit_code(), 1);
}

#[tokio::test]
async fn test_auth_error_mappings_and_inline_jump_password_fallback() {
    init_i18n();
    assert_eq!(AppError::Ssh(russh::Error::NoAuthMethod).exit_code(), 2);

    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");

    let bastion_addr =
        spawn_mock_server(11, MockAuthMode::Password("bastion-pw".to_string()), true).await;
    let target_addr =
        spawn_mock_server(12, MockAuthMode::Password("app-pw".to_string()), false).await;

    let mut target = make_node("app", target_addr, AuthType::Pass, "app-pw");
    target.jump = Some(format!(
        "alice@{}:{}",
        bastion_addr.ip(),
        bastion_addr.port()
    ));

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![target.clone()],
    };
    let (io, out) = piped_io(b"inline\nexit\n");
    let prompter = ScriptedPrompter::new("bastion-pw");
    let code = connect_node_with_options(
        &cfg,
        &target,
        &known,
        &prompter,
        io,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(prompter.calls.lock().unwrap().len(), 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("ECHO:inline"));
}

#[tokio::test]
async fn test_nonblocking_fd_reader_cancels_cleanly_without_orphan_thread() {
    init_i18n();
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;
    let (a, b) = UnixStream::pair().unwrap();
    let fd = a.as_raw_fd();
    let mut reader = ssh_manager::ssh::pty::AsyncFdReader::new(fd).unwrap();
    let mut buf = [0u8; 16];
    let fut = tokio::io::AsyncReadExt::read(&mut reader, &mut buf);
    let timed = tokio::time::timeout(Duration::from_millis(40), fut).await;
    assert!(timed.is_err());
    drop(reader);
    // Original fd blocking flag must be restored on Drop
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert_eq!(flags & libc::O_NONBLOCK, 0);
    drop(a);
    drop(b);
}

struct HostKeyConfirmPrompter {
    accept: bool,
    seen_fingerprints: Mutex<Vec<String>>,
}

impl HostKeyConfirmPrompter {
    fn new(accept: bool) -> Self {
        Self {
            accept,
            seen_fingerprints: Mutex::new(Vec::new()),
        }
    }
}

impl InteractionPrompt for HostKeyConfirmPrompter {
    fn prompt_secret(&self, _prompt: &str) -> Result<String, AppError> {
        Ok(String::new())
    }

    fn prompt_text(&self, _prompt: &str) -> Result<String, AppError> {
        Ok(String::new())
    }

    fn confirm_host_key(
        &self,
        _host: &str,
        _port: u16,
        key_type: &str,
        fingerprint: &str,
    ) -> Result<bool, AppError> {
        self.seen_fingerprints
            .lock()
            .unwrap()
            .push(format!("{key_type}:{fingerprint}"));
        Ok(self.accept)
    }
}

#[tokio::test]
async fn test_tofu_host_key_confirmation_reject_and_accept() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let addr = spawn_mock_server(13, MockAuthMode::Password("pw".to_string()), false).await;
    let node = make_node("srv-tofu", addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };

    // Rejecting unknown host key must fail with exit code 5 and NOT create known_hosts entry
    let reject_prompter = HostKeyConfirmPrompter::new(false);
    let (io_rej, _) = piped_io(b"");
    let err = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &reject_prompter,
        io_rej,
        ConnectOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.exit_code(), 5);
    assert!(!known.exists());
    {
        let seen = reject_prompter.seen_fingerprints.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("SHA256:"));
    }

    // Accepting unknown host key records it and succeeds
    let accept_prompter = HostKeyConfirmPrompter::new(true);
    let (io_ok, _) = piped_io(b"exit\n");
    let code = connect_node_with_options(
        &cfg,
        &node,
        &known,
        &accept_prompter,
        io_ok,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert!(known.exists());
}

#[tokio::test]
async fn test_exec_node_command_streams_and_exit_status() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let addr = spawn_mock_server(14, MockAuthMode::Password("pw".to_string()), false).await;
    let node = make_node("srv-exec", addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("");

    let (io_ok, out_ok, err_ok) = piped_exec_io(b"");
    let code_ok = exec_node_command_with_options(
        &cfg,
        &node,
        &known,
        &prompter,
        "uname -a",
        io_ok,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code_ok, 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        String::from_utf8_lossy(&out_ok.lock().unwrap()),
        "Linux mock-host\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&err_ok.lock().unwrap()),
        "warn: mock\n"
    );

    let (io_fail, out_fail, err_fail) = piped_exec_io(b"");
    let code_fail = exec_node_command_with_options(
        &cfg,
        &node,
        &known,
        &prompter,
        "exit 42",
        io_fail,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(code_fail, 42);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(out_fail.lock().unwrap().is_empty());
    assert_eq!(
        String::from_utf8_lossy(&err_fail.lock().unwrap()),
        "failing\n"
    );
}

#[tokio::test]
async fn test_exec_nodes_parallel_captures_results_and_exit_codes() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let addr1 = spawn_mock_server(15, MockAuthMode::Password("pw".to_string()), false).await;
    let addr2 = spawn_mock_server(16, MockAuthMode::Password("pw".to_string()), false).await;

    let mut n1 = make_node("web-1", addr1, AuthType::Pass, "pw");
    n1.tags = "web,prod".to_string();
    let mut n2 = make_node("web-2", addr2, AuthType::Pass, "pw");
    n2.tags = "web,prod".to_string();
    // Closed ephemeral port to verify error isolation in parallel batch
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let mut n3 = make_node("web-down", closed_addr, AuthType::Pass, "pw");
    n3.tags = "web".to_string();

    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1.clone(), n2.clone(), n3.clone()],
    };
    let targets = vec![n1, n2, n3];
    let prompter = Arc::new(ScriptedPrompter::new(""));

    let outcomes = exec_nodes_parallel(
        &cfg,
        &targets,
        &known,
        prompter,
        "uname -a",
        2,
        ConnectOptions::default(),
    )
    .await;

    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].name, "web-1");
    assert_eq!(outcomes[0].exit_code, 0);
    assert_eq!(outcomes[0].stdout, "Linux mock-host\n");
    assert_eq!(outcomes[0].stderr, "warn: mock\n");
    assert!(outcomes[0].error.is_none());

    assert_eq!(outcomes[1].name, "web-2");
    assert_eq!(outcomes[1].exit_code, 0);
    assert_eq!(outcomes[1].stdout, "Linux mock-host\n");
    assert!(outcomes[1].error.is_none());

    assert_eq!(outcomes[2].name, "web-down");
    assert_ne!(outcomes[2].exit_code, 0);
    assert!(outcomes[2].error.is_some());
}

#[tokio::test]
async fn test_local_and_dynamic_socks5_forwarding_via_mock_ssh() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");

    // Ephemeral remote echo TCP service behind Mock SSH server
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = echo_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut reply = b"TCP_ECHO:".to_vec();
                    reply.extend_from_slice(&buf[..n]);
                    if s.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let ssh_addr = spawn_mock_server(17, MockAuthMode::Password("pw".to_string()), true).await;
    let node = make_node("tunnel-srv", ssh_addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("");

    let chain = establish_connection(
        &cfg,
        &node,
        &known,
        tmp.path(),
        &prompter,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    let handle = Arc::new(chain.target_handle);

    let local_spec = parse_local_forward(&format!(
        "127.0.0.1:0:{}:{}",
        echo_addr.ip(),
        echo_addr.port()
    ))
    .unwrap();
    let dyn_spec = parse_dynamic_forward("127.0.0.1:0").unwrap();
    let tunnels = start_forwards(Arc::clone(&handle), &[local_spec], &[dyn_spec])
        .await
        .unwrap();
    let local_listen = tunnels[0].local_addr;
    let socks_listen = tunnels[1].local_addr;

    // 1. Test -L local port forwarding
    let mut c_local = tokio::net::TcpStream::connect(local_listen).await.unwrap();
    c_local.write_all(b"ping-local\n").await.unwrap();
    let mut buf = [0u8; 64];
    let n = c_local.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"TCP_ECHO:ping-local\n");

    // 2. Test -D SOCKS5 dynamic proxy (IPv4 connect)
    let mut c_socks = tokio::net::TcpStream::connect(socks_listen).await.unwrap();
    c_socks.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut greet_rep = [0u8; 2];
    c_socks.read_exact(&mut greet_rep).await.unwrap();
    assert_eq!(greet_rep, [0x05, 0x00]);

    let ipv4 = match echo_addr.ip() {
        std::net::IpAddr::V4(v4) => v4.octets(),
        std::net::IpAddr::V6(_) => unreachable!(),
    };
    let port_be = echo_addr.port().to_be_bytes();
    let mut req = vec![0x05, 0x01, 0x00, 0x01];
    req.extend_from_slice(&ipv4);
    req.extend_from_slice(&port_be);
    c_socks.write_all(&req).await.unwrap();

    let mut conn_rep = [0u8; 10];
    c_socks.read_exact(&mut conn_rep).await.unwrap();
    assert_eq!(conn_rep[1], 0x00);

    c_socks.write_all(b"ping-socks\n").await.unwrap();
    let n2 = c_socks.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n2], b"TCP_ECHO:ping-socks\n");
}

#[tokio::test]
async fn test_upload_and_download_file_via_mock_ssh() {
    init_i18n();
    assert_eq!(
        shell_single_quote("/tmp/it's a file.bin"),
        "'/tmp/it'\\''s a file.bin'"
    );

    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let addr = spawn_mock_server(18, MockAuthMode::Password("pw".to_string()), false).await;
    let node = make_node("xfer-srv", addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("");

    let payload: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    let local_src = tmp.path().join("source.bin");
    fs::write(&local_src, &payload).unwrap();

    let remote_path = "/tmp/my dir/it's test.bin";
    let up_bytes = upload_file_to_node(
        &cfg,
        &node,
        &known,
        &prompter,
        &local_src,
        remote_path,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(up_bytes, payload.len() as u64);

    let local_dst = tmp.path().join("nested/downloaded.bin");
    let down_bytes = download_file_from_node(
        &cfg,
        &node,
        &known,
        &prompter,
        remote_path,
        &local_dst,
        ConnectOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(down_bytes, payload.len() as u64);
    assert_eq!(fs::read(&local_dst).unwrap(), payload);

    // Downloading non-existent remote file must return Err and not leave dest file
    let missing_dst = tmp.path().join("should_not_exist.bin");
    let err = download_file_from_node(
        &cfg,
        &node,
        &known,
        &prompter,
        "/tmp/missing.bin",
        &missing_dst,
        ConnectOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("No such remote file"));
    assert!(!missing_dst.exists());
}

#[tokio::test]
async fn test_sftp_upload_download_list_mkdir_rename_chmod_and_remove_via_mock_ssh() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let sftp_root = tmp.path().join("remote_root");
    fs::create_dir_all(&sftp_root).unwrap();
    let known = tmp.path().join("known_hosts");

    let addr = spawn_mock_server_with_sftp(
        21,
        MockAuthMode::Password("sftp-pw".to_string()),
        false,
        Some(sftp_root.clone()),
    )
    .await;
    let node = make_node("sftp-srv", addr, AuthType::Pass, "sftp-pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("");

    let client = SftpClient::connect_node(
        &cfg,
        &node,
        &known,
        tmp.path(),
        &prompter,
        ConnectOptions::default(),
    )
    .await
    .unwrap();

    assert_eq!(client.canonicalize(".").await.unwrap(), "/");
    client.mkdir("/work").await.unwrap();

    let payload: Vec<u8> = (0..=255u8).cycle().take(128 * 1024 + 7).collect();
    let local_src = tmp.path().join("big.bin");
    fs::write(&local_src, &payload).unwrap();

    let cancel = AtomicBool::new(false);
    let mut seen_bytes = 0u64;
    let uploaded = client
        .upload_file_with_progress(&local_src, "/work/big.bin", &cancel, &mut |done, total| {
            assert_eq!(total, payload.len() as u64);
            seen_bytes = done;
        })
        .await
        .unwrap();
    assert_eq!(uploaded, payload.len() as u64);
    assert_eq!(seen_bytes, payload.len() as u64);

    let entries = client.list_dir("/work").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "big.bin");
    assert_eq!(entries[0].size, payload.len() as u64);

    client.chmod("/work/big.bin", 0o750).await.unwrap();
    client
        .rename("/work/big.bin", "/work/renamed.bin")
        .await
        .unwrap();

    let downloaded_path = tmp.path().join("dl/out.bin");
    let got = client
        .download_file_with_progress(
            "/work/renamed.bin",
            &downloaded_path,
            &cancel,
            &mut |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(got, payload.len() as u64);
    assert_eq!(fs::read(&downloaded_path).unwrap(), payload);

    client.remove_recursive("/work").await.unwrap();
    assert!(!sftp_root.join("work").exists());
    let _ = client.close().await;
}

#[tokio::test]
async fn test_sftp_recursive_directory_upload_download_and_parallel_put() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let root1 = tmp.path().join("r1");
    let root2 = tmp.path().join("r2");
    fs::create_dir_all(&root1).unwrap();
    fs::create_dir_all(&root2).unwrap();
    let known = tmp.path().join("known_hosts");

    let addr1 = spawn_mock_server_with_sftp(
        22,
        MockAuthMode::Password("pw".to_string()),
        false,
        Some(root1.clone()),
    )
    .await;
    let addr2 = spawn_mock_server_with_sftp(
        23,
        MockAuthMode::Password("pw".to_string()),
        false,
        Some(root2.clone()),
    )
    .await;

    let n1 = make_node("web-1", addr1, AuthType::Pass, "pw");
    let n2 = make_node("web-2", addr2, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![n1.clone(), n2.clone()],
    };
    let prompter = Arc::new(ScriptedPrompter::new(""));

    let local_dir = tmp.path().join("bundle");
    fs::create_dir_all(local_dir.join("sub")).unwrap();
    fs::write(local_dir.join("a.txt"), b"alpha").unwrap();
    fs::write(local_dir.join("sub/b.txt"), b"beta-nested").unwrap();

    let outcomes = upload_path_to_nodes_parallel(
        &cfg,
        &[n1.clone(), n2.clone()],
        &known,
        prompter.clone(),
        &local_dir,
        "/deploy/",
        true,
        2,
        ConnectOptions::default(),
    )
    .await;
    assert_eq!(outcomes.len(), 2);
    assert!(outcomes.iter().all(|o| o.ok && o.files == 2));
    assert_eq!(
        fs::read(root1.join("deploy/bundle/a.txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(
        fs::read(root2.join("deploy/bundle/sub/b.txt")).unwrap(),
        b"beta-nested"
    );

    // Verify single-node download_path_from_node recursively
    let cancel = AtomicBool::new(false);
    let dl_dest = tmp.path().join("restored");
    let summary = download_path_from_node(
        &cfg,
        &n1,
        &known,
        prompter.as_ref(),
        "/deploy/bundle",
        &dl_dest,
        true,
        ConnectOptions::default(),
        &cancel,
        None,
    )
    .await
    .unwrap();
    assert!(summary.used_sftp);
    assert_eq!(summary.files, 2);
    assert_eq!(fs::read(dl_dest.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(dl_dest.join("sub/b.txt")).unwrap(), b"beta-nested");

    // Non-recursive upload of a directory must return a helpful error
    let non_rec_err = upload_path_to_node(
        &cfg,
        &n1,
        &known,
        prompter.as_ref(),
        &local_dir,
        "/bad",
        false,
        ConnectOptions::default(),
        &cancel,
        None,
    )
    .await
    .unwrap_err();
    assert!(non_rec_err.to_string().contains("-r/--recursive"));
}

#[tokio::test]
async fn test_sftp_over_jump_host_and_path_traversal_protection() {
    init_i18n();
    assert!(sanitize_relative_component("safe_file.txt").is_ok());
    assert!(sanitize_relative_component("..").is_err());
    assert!(sanitize_relative_component(".").is_err());
    assert!(sanitize_relative_component("a/b").is_err());
    assert!(sanitize_relative_component("").is_err());

    let tmp = TempDir::new().unwrap();
    let target_root = tmp.path().join("target_root");
    fs::create_dir_all(&target_root).unwrap();
    let known = tmp.path().join("known_hosts");

    let jump_addr =
        spawn_mock_server(24, MockAuthMode::Password("jump-pw".to_string()), true).await;
    let target_addr = spawn_mock_server_with_sftp(
        25,
        MockAuthMode::Password("tgt-pw".to_string()),
        false,
        Some(target_root.clone()),
    )
    .await;

    let jump_node = make_node("bastion", jump_addr, AuthType::Pass, "jump-pw");
    let mut target_node = make_node("internal", target_addr, AuthType::Pass, "tgt-pw");
    target_node.jump = Some("bastion".to_string());
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![jump_node, target_node.clone()],
    };
    let prompter = ScriptedPrompter::new("");

    let local_src = tmp.path().join("jump.txt");
    fs::write(&local_src, b"via-jump-sftp").unwrap();

    let cancel = AtomicBool::new(false);
    let summary = upload_path_to_node(
        &cfg,
        &target_node,
        &known,
        &prompter,
        &local_src,
        "/jump.txt",
        false,
        ConnectOptions::default(),
        &cancel,
        None,
    )
    .await
    .unwrap();
    assert!(summary.used_sftp);
    assert_eq!(
        fs::read(target_root.join("jump.txt")).unwrap(),
        b"via-jump-sftp"
    );
}

#[tokio::test]
async fn test_sftp_shell_parser_and_interactive_commands_via_mock_ssh() {
    init_i18n();
    assert_eq!(
        parse_sftp_command("put -r \"my local dir\" '/remote path/target'").unwrap(),
        SftpShellCmd::Put {
            recursive: true,
            local: PathBuf::from("my local dir"),
            remote: Some("/remote path/target".to_string()),
        }
    );
    assert_eq!(
        parse_sftp_command("chmod 755 script.sh").unwrap(),
        SftpShellCmd::Chmod {
            mode: 0o755,
            path: "script.sh".to_string(),
        }
    );
    assert_eq!(parse_sftp_command("lcd").unwrap(), SftpShellCmd::LCd(None));
    assert_eq!(
        parse_sftp_command("lcd -").unwrap(),
        SftpShellCmd::LCd(Some(PathBuf::from("-")))
    );
    assert_eq!(
        parse_sftp_command("cd -").unwrap(),
        SftpShellCmd::Cd(Some("-".to_string()))
    );
    assert!(parse_sftp_command("put \"unclosed").is_err());
    assert!(parse_sftp_command("unknown_cmd").is_err());

    let tmp = TempDir::new().unwrap();
    let sftp_root = tmp.path().join("remote_root");
    let local_dir = tmp.path().join("local_dir");
    fs::create_dir_all(&sftp_root).unwrap();
    fs::create_dir_all(&local_dir).unwrap();
    // On macOS /var is a symlink to /private/var, and SftpShellState canonicalizes
    // local_cwd, so assertions must use canonicalized paths
    let local_dir = local_dir.canonicalize().unwrap();
    let known = tmp.path().join("known_hosts");

    let addr = spawn_mock_server_with_sftp(
        26,
        MockAuthMode::Password("pw".to_string()),
        false,
        Some(sftp_root.clone()),
    )
    .await;
    let node = make_node("shell-srv", addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let prompter = ScriptedPrompter::new("");

    let client = SftpClient::connect_node(
        &cfg,
        &node,
        &known,
        tmp.path(),
        &prompter,
        ConnectOptions::default(),
    )
    .await
    .unwrap();

    let mut state = SftpShellState::new("/".to_string(), local_dir.clone());
    fs::write(local_dir.join("note.txt"), b"from-sftp-shell").unwrap();
    let local_sub = local_dir.join("sub");
    fs::create_dir_all(&local_sub).unwrap();

    for line in [
        "mkdir proj",
        "cd proj",
        "put note.txt",
        "ls",
        "rename note.txt moved.txt",
        "chmod 640 moved.txt",
        "get moved.txt fetched.txt",
        "rm moved.txt",
        "cd ..",
        "cd -",
        "cd -",
        "rmdir proj",
    ] {
        let cmd = parse_sftp_command(line).unwrap();
        assert!(execute_sftp_shell_cmd(&client, &mut state, cmd)
            .await
            .unwrap());
    }
    assert_eq!(state.remote_cwd, "/");
    assert_eq!(state.remote_prev.as_deref(), Some("/proj"));

    // Test lcd sub / lcd - / lcd (home) / lcd - roundtrip
    for (line, expected_dir) in [("lcd sub", local_sub.clone()), ("lcd -", local_dir.clone())] {
        let cmd = parse_sftp_command(line).unwrap();
        assert!(execute_sftp_shell_cmd(&client, &mut state, cmd)
            .await
            .unwrap());
        assert_eq!(state.local_cwd, expected_dir);
    }
    let bare_lcd = parse_sftp_command("lcd").unwrap();
    assert!(execute_sftp_shell_cmd(&client, &mut state, bare_lcd)
        .await
        .unwrap());
    assert_eq!(state.local_prev.as_deref(), Some(local_dir.as_path()));
    assert_eq!(
        fs::read(local_dir.join("fetched.txt")).unwrap(),
        b"from-sftp-shell"
    );
    assert!(!sftp_root.join("proj").exists());
    assert!(
        !execute_sftp_shell_cmd(&client, &mut state, SftpShellCmd::Exit)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn test_reverse_port_forwarding_via_mock_ssh() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let known = tmp.path().join("known_hosts");
    let ssh_addr = spawn_mock_server(27, MockAuthMode::Password("pw".to_string()), true).await;
    let node = make_node("rev-srv", ssh_addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };

    // Local TCP echo service that remote connections should reach via -R
    let local_echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_port = local_echo.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = local_echo.accept().await {
            let mut buf = [0u8; 64];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let mut out = b"REV:".to_vec();
            out.extend_from_slice(&buf[..n]);
            let _ = sock.write_all(&out).await;
            let _ = sock.shutdown().await;
        }
    });

    let mut chain = establish_connection(
        &cfg,
        &node,
        &known,
        tmp.path(),
        &ScriptedPrompter::new(""),
        ConnectOptions::default(),
    )
    .await
    .unwrap();

    let spec = parse_remote_forward(&format!("127.0.0.1:0:127.0.0.1:{local_port}")).unwrap();
    let rg = start_remote_forward(&mut chain.target_handle, &chain.remote_forwards, &spec)
        .await
        .unwrap();
    assert!(rg.bound_port > 0);

    // Connect to the mock server's listening port -> bridged back to local_echo
    let mut remote_client = tokio::net::TcpStream::connect(("127.0.0.1", rg.bound_port))
        .await
        .unwrap();
    remote_client.write_all(b"hello-rev").await.unwrap();
    let mut resp = Vec::new();
    remote_client.read_to_end(&mut resp).await.unwrap();
    assert_eq!(resp, b"REV:hello-rev");

    stop_remote_forward(
        &chain.target_handle,
        &chain.remote_forwards,
        &rg.bind_addr,
        rg.bound_port,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    echo_task.abort();
}

#[tokio::test]
async fn test_sftp_resume_and_incremental_sync_via_mock_ssh() {
    init_i18n();
    let tmp = TempDir::new().unwrap();
    let sftp_root = tmp.path().join("remote_root");
    let local_dir = tmp.path().join("local_dir");
    fs::create_dir_all(&sftp_root).unwrap();
    fs::create_dir_all(&local_dir).unwrap();
    let known = tmp.path().join("known_hosts");

    let addr = spawn_mock_server_with_sftp(
        28,
        MockAuthMode::Password("pw".to_string()),
        false,
        Some(sftp_root.clone()),
    )
    .await;
    let node = make_node("sftp-res", addr, AuthType::Pass, "pw");
    let cfg = ConfigFile {
        lang: None,
        nodes: vec![node.clone()],
    };
    let client = SftpClient::connect_node(
        &cfg,
        &node,
        &known,
        tmp.path(),
        &ScriptedPrompter::new(""),
        ConnectOptions::default(),
    )
    .await
    .unwrap();

    // 1. Upload resume: pre-seed partial prefix on remote + ensure cancel keeps partial and resume finishes remainder
    let full_up = local_dir.join("big.bin");
    let full_bytes: Vec<u8> = (0..128 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(&full_up, &full_bytes).unwrap();
    let pre_cancel = AtomicBool::new(true);
    let mut noop = |_, _| {};
    assert!(client
        .upload_file_with_options(
            &full_up,
            "/resume.bin",
            TransferOptions {
                resume: true,
                skip_unchanged: false,
            },
            &pre_cancel,
            &mut noop,
        )
        .await
        .is_err());
    // Seed 65536 bytes manually on remote to simulate interrupted upload
    fs::write(sftp_root.join("resume.bin"), &full_bytes[..65536]).unwrap();
    let active_cancel = AtomicBool::new(false);
    let resumed_up = client
        .upload_file_with_options(
            &full_up,
            "/resume.bin",
            TransferOptions {
                resume: true,
                skip_unchanged: false,
            },
            &active_cancel,
            &mut noop,
        )
        .await
        .unwrap();
    assert_eq!(resumed_up, (full_bytes.len() - 65536) as u64);
    assert_eq!(fs::read(sftp_root.join("resume.bin")).unwrap(), full_bytes);

    // 2. Download resume: pre-seed .sshm.part prefix and finish downloading remainder
    let dl_dest = local_dir.join("fetched.bin");
    let part_file = partial_download_path(&dl_dest);
    fs::write(&part_file, &full_bytes[..70000]).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&part_file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let part_mode_during = Arc::new(Mutex::new(None));
    let part_mode_during_cb = Arc::clone(&part_mode_during);
    let part_file_cb = part_file.clone();
    let mut capture_part_mode = |_, _| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&part_file_cb) {
                *part_mode_during_cb.lock().unwrap() = Some(meta.permissions().mode() & 0o777);
            }
        }
    };
    let resumed_dn = client
        .download_file_with_options(
            "/resume.bin",
            &dl_dest,
            TransferOptions {
                resume: true,
                skip_unchanged: false,
            },
            &active_cancel,
            &mut capture_part_mode,
        )
        .await
        .unwrap();
    assert_eq!(resumed_dn, (full_bytes.len() - 70000) as u64);
    assert_eq!(fs::read(&dl_dest).unwrap(), full_bytes);
    assert!(!part_file.exists());
    #[cfg(unix)]
    assert_eq!(*part_mode_during.lock().unwrap(), Some(0o600));

    // 3. Incremental sync: unchanged files are skipped, modified/new files are transferred
    let sync_src = tmp.path().join("sync_up");
    fs::create_dir_all(&sync_src).unwrap();
    fs::write(sync_src.join("a.txt"), b"alpha-1").unwrap();
    fs::write(sync_src.join("b.txt"), b"beta-1").unwrap();
    let mut prog_noop = |_| {};
    let s1 = client
        .sync_upload_dir(&sync_src, "/synced", false, &active_cancel, &mut prog_noop)
        .await
        .unwrap();
    assert_eq!(s1.transferred_files, 2);
    assert_eq!(s1.skipped_files, 0);

    // Second sync: unchanged b.txt skipped, modified a.txt (different length) + new c.txt transferred
    fs::write(sync_src.join("a.txt"), b"alpha-updated-len").unwrap();
    fs::write(sync_src.join("c.txt"), b"gamma-1").unwrap();
    let s2 = client
        .sync_upload_dir(&sync_src, "/synced", false, &active_cancel, &mut prog_noop)
        .await
        .unwrap();
    assert_eq!(s2.transferred_files, 2);
    assert_eq!(s2.skipped_files, 1);

    let sync_dn_dir = tmp.path().join("sync_dn");
    let d1 = client
        .sync_download_dir(
            "/synced",
            &sync_dn_dir,
            false,
            &active_cancel,
            &mut prog_noop,
        )
        .await
        .unwrap();
    assert_eq!(d1.transferred_files, 3);
    let d2 = client
        .sync_download_dir(
            "/synced",
            &sync_dn_dir,
            false,
            &active_cancel,
            &mut prog_noop,
        )
        .await
        .unwrap();
    assert_eq!(d2.transferred_files, 0);
    assert_eq!(d2.skipped_files, 3);
}
