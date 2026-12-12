use std::io;
use thiserror::Error;

pub const VERSION: &str = env!("SSHM_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum SshExitCode {
    Success = 0,
    Timeout = 1,
    AuthFailed = 2,
    ConnectionRefused = 3,
    HostUnreachable = 4,
    HostKeyFailed = 5,
    DnsFailed = 6,
}

impl SshExitCode {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    Message(String),

    #[error("Config file not found: {0}")]
    ConfigNotFound(String),

    #[error("Config file unreadable: {0}")]
    ConfigUnreadable(String),

    #[error("Config missing nodes: header")]
    MissingNodesHeader,

    #[error("YAML parse failed: {0}")]
    YamlParse(#[from] serde_yaml::Error),

    #[error("Config validation failed: {0}")]
    ConfigValidation(String),

    #[error("Jump config invalid: {0}")]
    JumpConfig(String),

    #[error("Connection timeout: {0}")]
    Timeout(String),

    #[error("Auth failed: {0}")]
    AuthFailed(String),

    #[error("Connection refused: {0}")]
    ConnectionRefused(String),

    #[error("Host unreachable: {0}")]
    HostUnreachable(String),

    #[error("Host key verification failed: {0}")]
    HostKeyMismatch(String),

    #[error("Failed to resolve hostname: {0}")]
    DnsResolution(String),

    #[error("SSH protocol error: {0}")]
    Ssh(#[from] russh::Error),

    #[error("IO error: {0}")]
    Io(#[from] io::Error),
}

impl AppError {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Timeout(_) => SshExitCode::Timeout.as_i32(),
            Self::AuthFailed(_) => SshExitCode::AuthFailed.as_i32(),
            Self::ConnectionRefused(_) => SshExitCode::ConnectionRefused.as_i32(),
            Self::HostUnreachable(_) => SshExitCode::HostUnreachable.as_i32(),
            Self::HostKeyMismatch(_) => SshExitCode::HostKeyFailed.as_i32(),
            Self::DnsResolution(_) => SshExitCode::DnsFailed.as_i32(),
            Self::Ssh(err) => match err {
                russh::Error::InactivityTimeout | russh::Error::KeepaliveTimeout => {
                    SshExitCode::Timeout.as_i32()
                }
                russh::Error::NotAuthenticated | russh::Error::NoAuthMethod => {
                    SshExitCode::AuthFailed.as_i32()
                }
                russh::Error::IO(io_err) => io_kind_to_exit_code(io_err.kind()),
                _ => 1,
            },
            Self::Io(err) => io_kind_to_exit_code(err.kind()),
            _ => 1,
        }
    }
}

fn io_kind_to_exit_code(kind: io::ErrorKind) -> i32 {
    match kind {
        io::ErrorKind::TimedOut => SshExitCode::Timeout.as_i32(),
        io::ErrorKind::ConnectionRefused => SshExitCode::ConnectionRefused.as_i32(),
        io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
            SshExitCode::HostUnreachable.as_i32()
        }
        io::ErrorKind::PermissionDenied => SshExitCode::AuthFailed.as_i32(),
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn test_exit_code_mapping() {
        assert_eq!(SshExitCode::Success.as_i32(), 0);
        assert_eq!(SshExitCode::Timeout.as_i32(), 1);
        assert_eq!(SshExitCode::AuthFailed.as_i32(), 2);
        assert_eq!(SshExitCode::ConnectionRefused.as_i32(), 3);
        assert_eq!(SshExitCode::HostUnreachable.as_i32(), 4);
        assert_eq!(SshExitCode::HostKeyFailed.as_i32(), 5);
        assert_eq!(SshExitCode::DnsFailed.as_i32(), 6);

        assert_eq!(AppError::AuthFailed("bad pass".into()).exit_code(), 2);
        assert_eq!(AppError::HostKeyMismatch("changed".into()).exit_code(), 5);
        assert_eq!(AppError::DnsResolution("nxdomain".into()).exit_code(), 6);
        assert_eq!(
            AppError::Io(io::Error::from(io::ErrorKind::ConnectionRefused)).exit_code(),
            3
        );
        assert_eq!(
            AppError::Io(io::Error::from(io::ErrorKind::TimedOut)).exit_code(),
            1
        );
        assert_eq!(
            AppError::Io(io::Error::from(io::ErrorKind::HostUnreachable)).exit_code(),
            4
        );
    }

    #[test]
    fn test_embedded_version_matches_file() {
        let file_ver = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/VERSION"))
            .expect("VERSION file missing");
        assert_eq!(VERSION, file_ver.trim());
    }
}
