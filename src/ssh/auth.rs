use crate::config::model::AuthType;
use crate::config::secret::{
    expand_tilde, resolve_password_with, run_secret_command, SecretResult,
};
use crate::error::AppError;
use crate::ssh::client::SshClientHandler;
use crate::t;
use russh::client::{Handle, KeyboardInteractiveAuthResponse};
use russh_keys::agent::client::AgentClient;
use russh_keys::key::PrivateKeyWithHashAlg;
use russh_keys::load_secret_key;
use ssh_key::HashAlg;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub trait InteractionPrompt: Send + Sync {
    fn prompt_secret(&self, prompt: &str) -> Result<String, AppError>;
    fn prompt_text(&self, prompt: &str) -> Result<String, AppError>;
    fn confirm_host_key(
        &self,
        _host: &str,
        _port: u16,
        _key_type: &str,
        _fingerprint: &str,
    ) -> Result<bool, AppError> {
        Ok(true)
    }
}

pub struct TtyPrompter;

impl InteractionPrompt for TtyPrompter {
    fn prompt_secret(&self, prompt: &str) -> Result<String, AppError> {
        let mut stderr = io::stderr();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;

        struct EchoOffGuard {
            fd: i32,
            orig: libc::termios,
            active: bool,
        }
        impl Drop for EchoOffGuard {
            fn drop(&mut self) {
                if self.active {
                    unsafe {
                        libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
                    }
                }
            }
        }

        let stdin_fd = libc::STDIN_FILENO;
        let guard = unsafe {
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::isatty(stdin_fd) == 1 && libc::tcgetattr(stdin_fd, &mut orig) == 0 {
                let mut no_echo = orig;
                no_echo.c_lflag &= !libc::ECHO;
                libc::tcsetattr(stdin_fd, libc::TCSANOW, &no_echo);
                EchoOffGuard {
                    fd: stdin_fd,
                    orig,
                    active: true,
                }
            } else {
                EchoOffGuard {
                    fd: stdin_fd,
                    orig,
                    active: false,
                }
            }
        };

        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        drop(guard);
        writeln!(stderr)?;
        Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string())
    }

    fn prompt_text(&self, prompt: &str) -> Result<String, AppError> {
        let mut stderr = io::stderr();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string())
    }

    fn confirm_host_key(
        &self,
        host: &str,
        port: u16,
        key_type: &str,
        fingerprint: &str,
    ) -> Result<bool, AppError> {
        let mut stderr = io::stderr();
        writeln!(
            stderr,
            "{}",
            t!(
                "ssh.auth.host_key_verify",
                "host",
                &host,
                "port",
                &port.to_string(),
                "key_type",
                key_type,
                "fingerprint",
                fingerprint
            )
        )?;
        for _ in 0..3 {
            let answer = self.prompt_text(t!("ssh.auth.prompt_yes_no").as_str())?;
            match answer.trim().to_ascii_lowercase().as_str() {
                "yes" | "y" => return Ok(true),
                "no" | "n" => return Ok(false),
                "" => return Ok(false),
                _ => {
                    writeln!(stderr, "{}", t!("ssh.auth.enter_yes_no"))?;
                }
            }
        }
        Ok(false)
    }
}

#[derive(Debug, Clone)]
pub struct AuthTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth_type: AuthType,
    pub pass: String,
    pub keypath: String,
    pub allow_password_fallback: bool,
}

fn resolve_pass_field(raw: &str) -> String {
    match resolve_password_with(raw, |name| std::env::var(name).ok(), run_secret_command) {
        SecretResult::Resolved(val) => val,
        SecretResult::MissingEnv(name) => {
            eprintln!("{}", t!("auth.warn_env_not_set", "name", name));
            String::new()
        }
        SecretResult::CommandFailed(err) => {
            eprintln!("{}", t!("auth.warn_secret_cmd_failed", "err", err));
            String::new()
        }
    }
}

async fn try_keyboard_interactive(
    handle: &mut Handle<SshClientHandler>,
    user: &str,
    initial_pass: &str,
    prompter: &dyn InteractionPrompt,
) -> Result<bool, AppError> {
    let mut resp = match tokio::time::timeout(
        std::time::Duration::from_secs(15),
        handle.authenticate_keyboard_interactive_start(user, None::<String>),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(russh::Error::Disconnect | russh::Error::NoAuthMethod)) => return Ok(false),
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => {
            return Err(AppError::Timeout(t!(
                "auth.interactive_timeout",
                "user",
                user
            )))
        }
    };

    let mut used_initial = false;
    loop {
        match resp {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                if !name.trim().is_empty() {
                    eprintln!("{name}");
                }
                if !instructions.trim().is_empty() {
                    eprintln!("{instructions}");
                }
                let mut answers = Vec::with_capacity(prompts.len());
                for p in prompts {
                    let is_pw_prompt =
                        !p.echo && p.prompt.to_ascii_lowercase().contains("password");
                    if is_pw_prompt && !used_initial && !initial_pass.is_empty() {
                        used_initial = true;
                        answers.push(initial_pass.to_string());
                    } else if p.echo {
                        answers.push(prompter.prompt_text(&p.prompt)?);
                    } else {
                        answers.push(prompter.prompt_secret(&p.prompt)?);
                    }
                }
                resp = match tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    handle.authenticate_keyboard_interactive_respond(answers),
                )
                .await
                {
                    Ok(Ok(r)) => r,
                    Ok(Err(russh::Error::Disconnect | russh::Error::NoAuthMethod)) => {
                        return Ok(false)
                    }
                    Ok(Err(e)) => return Err(e.into()),
                    Err(_) => {
                        return Err(AppError::Timeout(t!(
                            "auth.interactive_timeout",
                            "user",
                            user
                        )))
                    }
                };
            }
        }
    }
}

async fn authenticate_key_file(
    handle: &mut Handle<SshClientHandler>,
    user: &str,
    key_path: &Path,
    passphrase_hint: &str,
    prompter: &dyn InteractionPrompt,
) -> Result<bool, AppError> {
    if !key_path.is_file() {
        return Ok(false);
    }

    let key = match load_secret_key(
        key_path,
        (!passphrase_hint.is_empty()).then_some(passphrase_hint),
    ) {
        Ok(k) => k,
        Err(russh_keys::Error::KeyIsEncrypted) | Err(_) if passphrase_hint.is_empty() => {
            let prompt = format!("Enter passphrase for key '{}': ", key_path.display());
            let entered = prompter.prompt_secret(&prompt)?;
            load_secret_key(key_path, Some(entered.as_str())).map_err(|e| {
                AppError::AuthFailed(t!("auth.key_decrypt_failed", "e", e.to_string()))
            })?
        }
        Err(e) => {
            return Err(AppError::AuthFailed(t!(
                "auth.key_load_failed",
                "e",
                e.to_string()
            )))
        }
    };

    let key = Arc::new(key);
    let hash_candidates: Vec<Option<HashAlg>> = if key.algorithm().is_rsa() {
        vec![Some(HashAlg::Sha512), Some(HashAlg::Sha256), None]
    } else {
        vec![None]
    };

    for hash in hash_candidates {
        let with_alg = PrivateKeyWithHashAlg::new(Arc::clone(&key), hash).map_err(|e| {
            AppError::AuthFailed(t!("auth.key_sign_alg_init_failed", "e", e.to_string()))
        })?;
        if handle.authenticate_publickey(user, with_alg).await? {
            return Ok(true);
        }
    }

    Ok(false)
}

async fn try_ssh_agent(
    handle: &mut Handle<SshClientHandler>,
    user: &str,
) -> Result<bool, AppError> {
    let Ok(sock) = std::env::var("SSH_AUTH_SOCK") else {
        return Ok(false);
    };
    if sock.trim().is_empty() {
        return Ok(false);
    }
    let Ok(stream) = tokio::net::UnixStream::connect(&sock).await else {
        return Ok(false);
    };
    let mut agent = AgentClient::connect(stream);
    let Ok(identities) = agent.request_identities().await else {
        return Ok(false);
    };
    for pubkey in identities {
        if let Ok(true) = handle
            .authenticate_publickey_with(user, pubkey, &mut agent)
            .await
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Authenticated,
    NeedsKeyboardInteractive { initial_pass: String },
}

pub async fn authenticate_session(
    handle: &mut Handle<SshClientHandler>,
    target: &AuthTarget,
    home: &Path,
    prompter: &dyn InteractionPrompt,
) -> Result<AuthOutcome, AppError> {
    let resolved_pass = resolve_pass_field(&target.pass);

    match target.auth_type {
        AuthType::Pass => {
            let pass = if resolved_pass.is_empty() {
                prompter
                    .prompt_secret(&format!("{}@{}'s password: ", target.user, target.host))
                    .unwrap_or_default()
            } else {
                resolved_pass
            };

            if !pass.is_empty() && handle.authenticate_password(&target.user, &pass).await? {
                return Ok(AuthOutcome::Authenticated);
            }

            Ok(AuthOutcome::NeedsKeyboardInteractive { initial_pass: pass })
        }
        AuthType::Key => {
            if !target.keypath.trim().is_empty() {
                let key_path = expand_tilde(target.keypath.trim(), home);
                if !key_path.is_file() {
                    return Err(AppError::AuthFailed(t!(
                        "auth.key_file_not_found",
                        "path",
                        key_path.display().to_string()
                    )));
                }
                if authenticate_key_file(handle, &target.user, &key_path, &resolved_pass, prompter)
                    .await?
                {
                    return Ok(AuthOutcome::Authenticated);
                }
            } else {
                if try_ssh_agent(handle, &target.user).await? {
                    return Ok(AuthOutcome::Authenticated);
                }
                let defaults: [PathBuf; 3] = [
                    home.join(".ssh/id_ed25519"),
                    home.join(".ssh/id_rsa"),
                    home.join(".ssh/id_ecdsa"),
                ];
                for candidate in defaults {
                    if authenticate_key_file(
                        handle,
                        &target.user,
                        &candidate,
                        &resolved_pass,
                        prompter,
                    )
                    .await?
                    {
                        return Ok(AuthOutcome::Authenticated);
                    }
                }
            }

            if target.allow_password_fallback {
                let prompt = format!("{}@{}'s password: ", target.user, target.host);
                if let Ok(entered) = prompter.prompt_secret(&prompt) {
                    if !entered.is_empty()
                        && handle.authenticate_password(&target.user, &entered).await?
                    {
                        return Ok(AuthOutcome::Authenticated);
                    }
                    return Ok(AuthOutcome::NeedsKeyboardInteractive {
                        initial_pass: entered,
                    });
                }
            }

            Ok(AuthOutcome::NeedsKeyboardInteractive {
                initial_pass: resolved_pass,
            })
        }
    }
}

pub async fn authenticate_keyboard_interactive_only(
    handle: &mut Handle<SshClientHandler>,
    target: &AuthTarget,
    initial_pass: &str,
    prompter: &dyn InteractionPrompt,
) -> Result<(), AppError> {
    match try_keyboard_interactive(handle, &target.user, initial_pass, prompter).await {
        Ok(true) => Ok(()),
        Ok(false) | Err(AppError::Ssh(russh::Error::Disconnect | russh::Error::NoAuthMethod)) => {
            Err(AppError::AuthFailed(t!(
                "auth.auth_failed_user_host",
                "user",
                target.user,
                "host",
                target.host
            )))
        }
        Err(e) => Err(e),
    }
}
