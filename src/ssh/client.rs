use crate::error::AppError;
use crate::ssh::forward::{lookup_remote_forward, RemoteForwardRegistry};
use crate::t;
use async_trait::async_trait;
use russh::client::{self, Msg};
use russh::Channel;
use russh_keys::known_hosts::{check_known_hosts_path, learn_known_hosts_path};
use ssh_key::{HashAlg, PublicKey};
use std::path::{Path, PathBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

const SYSTEM_KNOWN_HOSTS_PATH: &str = "/etc/ssh/ssh_known_hosts";

pub struct HostKeyConfirmRequest {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint: String,
    pub reply: oneshot::Sender<Result<bool, AppError>>,
}

pub struct SshClientHandler {
    pub host: String,
    pub port: u16,
    pub known_hosts_path: PathBuf,
    pub confirm_tx: Option<mpsc::Sender<HostKeyConfirmRequest>>,
    pub remote_forwards: RemoteForwardRegistry,
}

impl SshClientHandler {
    fn check_single_known_hosts(
        &self,
        path: &Path,
        server_public_key: &PublicKey,
    ) -> Result<bool, AppError> {
        match check_known_hosts_path(&self.host, self.port, server_public_key, path) {
            Ok(matched) => Ok(matched),
            Err(russh_keys::Error::KeyChanged { line }) => Err(AppError::HostKeyMismatch(format!(
                "{}:{} host key changed ({} line {line})",
                self.host,
                self.port,
                path.display()
            ))),
            Err(err) => Err(AppError::Message(t!(
                "ssh.client.known_hosts_verify_failed",
                "path",
                path.display().to_string(),
                "err",
                err.to_string()
            ))),
        }
    }
}

#[async_trait]
impl client::Handler for SshClientHandler {
    type Error = AppError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        if self.check_single_known_hosts(&self.known_hosts_path, server_public_key)? {
            return Ok(true);
        }

        let sys_kh = Path::new(SYSTEM_KNOWN_HOSTS_PATH);
        if sys_kh.is_file() && self.check_single_known_hosts(sys_kh, server_public_key)? {
            return Ok(true);
        }

        let Some(tx) = &self.confirm_tx else {
            return Err(AppError::HostKeyMismatch(t!(
                "ssh.client.host_key_confirm_interrupted",
                "host",
                &self.host,
                "port",
                &self.port.to_string()
            )));
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        let req = HostKeyConfirmRequest {
            host: self.host.clone(),
            port: self.port,
            key_type: server_public_key.algorithm().as_str().to_string(),
            fingerprint: server_public_key.fingerprint(HashAlg::Sha256).to_string(),
            reply: reply_tx,
        };
        if tx.send(req).await.is_err() {
            return Err(AppError::HostKeyMismatch(t!(
                "ssh.client.host_key_confirm_interrupted",
                "host",
                &self.host,
                "port",
                &self.port.to_string()
            )));
        }
        match reply_rx.await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return Err(AppError::HostKeyMismatch(t!(
                    "ssh.client.host_key_refused",
                    "host",
                    self.host.clone(),
                    "port",
                    self.port.to_string()
                )));
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(AppError::HostKeyMismatch(t!(
                    "ssh.client.host_key_confirm_interrupted",
                    "host",
                    &self.host,
                    "port",
                    &self.port.to_string()
                )));
            }
        }

        if let Err(e) = learn_known_hosts_path(
            &self.host,
            self.port,
            server_public_key,
            &self.known_hosts_path,
        ) {
            return Err(AppError::Message(t!(
                "ssh.client.known_hosts_write_failed",
                "path",
                &self.known_hosts_path.display().to_string(),
                "e",
                &e.to_string()
            )));
        }
        Ok(true)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let Ok(port) = u16::try_from(connected_port) else {
            return Ok(());
        };
        if let Some((target_host, target_port)) =
            lookup_remote_forward(&self.remote_forwards, connected_address, port)
        {
            tokio::spawn(async move {
                if let Ok(mut tcp) = TcpStream::connect((target_host.as_str(), target_port)).await {
                    let mut ssh_stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ssh_stream).await;
                }
            });
        }
        Ok(())
    }
}
