use crate::error::AppError;
use async_trait::async_trait;
use russh::client;
use russh_keys::known_hosts::{check_known_hosts_path, learn_known_hosts_path};
use ssh_key::PublicKey;
use std::path::PathBuf;

pub struct SshClientHandler {
    pub host: String,
    pub port: u16,
    pub known_hosts_path: PathBuf,
}

#[async_trait]
impl client::Handler for SshClientHandler {
    type Error = AppError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        match check_known_hosts_path(
            &self.host,
            self.port,
            server_public_key,
            &self.known_hosts_path,
        ) {
            Ok(true) => Ok(true),
            Ok(false) => {
                if let Err(e) = learn_known_hosts_path(
                    &self.host,
                    self.port,
                    server_public_key,
                    &self.known_hosts_path,
                ) {
                    return Err(AppError::Message(format!(
                        "写入 known_hosts 失败 ({}): {e}",
                        self.known_hosts_path.display()
                    )));
                }
                Ok(true)
            }
            Err(russh_keys::Error::KeyChanged { line }) => Err(AppError::HostKeyMismatch(format!(
                "{}:{} 主机密钥已变更 (known_hosts 第 {line} 行)",
                self.host, self.port
            ))),
            Err(err) => Err(AppError::Message(format!("校验 known_hosts 失败: {err}"))),
        }
    }
}
