//! SSH server. Public-key auth against /var/local/dwindle/authorized_keys
//! (re-read on every attempt); sessions talk to the built-in console, and
//! the `sftp` subsystem serves the filesystem.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

use crate::console::{self, After};
use crate::control::{self, Mode};
use crate::{log, rng, sftp};

const HOST_KEY: &str = "/var/local/dwindle/ssh_host_ed25519_key";
const AUTHORIZED_KEYS: &str = "/var/local/dwindle/authorized_keys";
const PROMPT: &[u8] = b"dwindle> ";
const MAX_LINE: usize = 1024;
const MAX_STDIN: usize = 40 << 20;

fn host_key() -> io::Result<PrivateKey> {
    if let Ok(key) = PrivateKey::read_openssh_file(HOST_KEY) {
        return Ok(key);
    }
    let mut seed = [0u8; 32];
    rng::read_urandom(&mut seed)?;
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    let pem = key.to_openssh(LineEnding::LF).map_err(io::Error::other)?;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(HOST_KEY)?;
    io::Write::write_all(&mut file, pem.as_bytes())?;
    file.sync_all()?;
    log!("ssh: generated host key {}", key.public_key().fingerprint(HashAlg::Sha256));
    Ok(key)
}

fn authorized(key: &PublicKey) -> bool {
    let Ok(text) = std::fs::read_to_string(AUTHORIZED_KEYS) else {
        log!("ssh: {AUTHORIZED_KEYS} unreadable; nobody can log in");
        return false;
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| PublicKey::from_openssh(l).ok())
        .any(|k| k.key_data() == key.key_data())
}

pub async fn serve(mode: Mode, port: u16) -> io::Result<()> {
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key()?],
        methods: russh::MethodSet::from(&[russh::MethodKind::PublicKey][..]),
        inactivity_timeout: Some(Duration::from_secs(3600)),
        auth_rejection_time: Duration::from_secs(1),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    log!("ssh: listening on port {port}");
    Server { mode }.run_on_socket(config, &listener).await
}

#[derive(Clone)]
struct Server {
    mode: Mode,
}

impl russh::server::Server for Server {
    type Handler = Client;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> Client {
        log!("ssh: connection from {}", peer.map_or("?".into(), |p| p.to_string()));
        Client { mode: self.mode, channels: HashMap::new(), unclaimed: HashMap::new() }
    }

    fn handle_session_error(&mut self, error: russh::Error) {
        log!("ssh: session error: {error}");
    }
}

enum Chan {
    Idle,
    Shell { line: Vec<u8>, escape: u8 },
    Exec { command: String, stdin: Vec<u8> },
}

struct Client {
    mode: Mode,
    channels: HashMap<ChannelId, Chan>,
    /// Channels whose request has not arrived yet. SFTP and `log -f` take
    /// theirs over; everything else drops it, since russh queues every
    /// packet for a live `Channel` and an unread one stalls the session.
    unclaimed: HashMap<ChannelId, Channel<Msg>>,
}

fn crlf(text: &str) -> Vec<u8> {
    text.replace('\n', "\r\n").into_bytes()
}

fn after(mode: Mode, what: After) {
    match what {
        After::Nothing => {}
        After::Reboot => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                control::bail(mode, "reboot requested over ssh");
            });
        }
        After::Suspend(wake) => {
            tokio::spawn(async move {
                // Let the reply reach the client before the link goes down.
                tokio::time::sleep(Duration::from_millis(500)).await;
                let _ = tokio::task::spawn_blocking(move || console::sleep(wake)).await;
            });
        }
    }
}

/// `log -f`: the recent log, then every new line until the client hangs up.
async fn follow(mut channel: Channel<Msg>) {
    let mut lines = log::subscribe();
    let mut backlog = log::recent(20).join("\n");
    backlog.push('\n');
    if channel.data_bytes(backlog.into_bytes()).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            line = lines.recv() => match line {
                Ok(line) => {
                    if channel.data_bytes(line.as_bytes().to_vec()).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    let _ = channel.data_bytes(format!("[{n} lines dropped]\n").into_bytes()).await;
                }
                Err(_) => return,
            },
            // EOF only means the client has no stdin to send (ssh -n, or
            // stdin from /dev/null); keep going until the channel closes.
            msg = channel.wait() => match msg {
                Some(russh::ChannelMsg::Close) | None => break,
                _ => {}
            },
        }
    }
    let _ = channel.exit_status(0).await;
    let _ = channel.close().await;
}

impl Client {
    fn finish_exec(&self, channel: ChannelId, command: &str, stdin: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        let out = console::run(command, stdin);
        session.data(channel, out.text.into_bytes())?;
        session.exit_status_request(channel, out.status)?;
        session.eof(channel)?;
        session.close(channel)?;
        after(self.mode, out.after);
        Ok(())
    }
}

/// Feeds terminal input to a line editor; returns false once the session
/// should close.
fn shell_input(
    mode: Mode,
    line: &mut Vec<u8>,
    escape: &mut u8,
    data: &[u8],
    channel: ChannelId,
    session: &mut Session,
) -> Result<bool, russh::Error> {
    let mut echo = Vec::new();
    for &b in data {
        // Swallow escape sequences (arrow keys and friends).
        match (*escape, b) {
            (0, 0x1b) => {
                *escape = 1;
                continue;
            }
            (1, b'[' | b'O') => {
                *escape = 2;
                continue;
            }
            (1, _) => {
                *escape = 0;
                continue;
            }
            (2, 0x40..=0x7e) => {
                *escape = 0;
                continue;
            }
            (2, _) => continue,
            _ => {}
        }
        match b {
            b'\r' | b'\n' => {
                echo.extend_from_slice(b"\r\n");
                let command = String::from_utf8_lossy(&std::mem::take(line)).trim().to_owned();
                if command == "exit" || command == "logout" {
                    session.data(channel, echo)?;
                    return Ok(false);
                }
                if console::wants_stdin(&command) {
                    echo.extend(crlf("this command reads stdin; run it as `ssh kindle install < FILE`\n"));
                } else {
                    let out = console::run(&command, &[]);
                    echo.extend(crlf(&out.text));
                    after(mode, out.after);
                }
                echo.extend_from_slice(PROMPT);
            }
            0x7f | 0x08 => {
                if line.pop().is_some() {
                    echo.extend_from_slice(b"\x08 \x08");
                }
            }
            0x03 => {
                line.clear();
                echo.extend_from_slice(b"^C\r\n");
                echo.extend_from_slice(PROMPT);
            }
            0x04 if line.is_empty() => {
                session.data(channel, echo)?;
                return Ok(false);
            }
            0x20..=0x7e if line.len() < MAX_LINE => {
                line.push(b);
                echo.push(b);
            }
            _ => {}
        }
    }
    session.data(channel, echo)?;
    Ok(true)
}

impl russh::server::Handler for Client {
    type Error = russh::Error;

    async fn auth_publickey_offered(&mut self, _user: &str, offer: PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        Ok(if authorized(offer.public_key) { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        if authorized(key.public_key) {
            log!("ssh: {user} logged in with {}", key.public_key.fingerprint(HashAlg::Sha256));
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), Chan::Idle);
        self.unclaimed.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.unclaimed.remove(&channel);
        session.channel_success(channel)?;
        self.channels.insert(channel, Chan::Shell { line: Vec::new(), escape: 0 });
        let deadman = match control::deadman_remaining() {
            Some(d) => format!("dead-man timer: reboot in {}s; `stay` to keep running\n", d.as_secs()),
            None => String::new(),
        };
        let mut banner = crlf(&format!(
            "dwindle {}: no shell here, type `help`\n{deadman}",
            env!("CARGO_PKG_VERSION")
        ));
        banner.extend_from_slice(PROMPT);
        session.data(channel, banner)
    }

    async fn exec_request(&mut self, channel: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        let handle = self.unclaimed.remove(&channel);
        session.channel_success(channel)?;
        if console::wants_follow(&command) {
            self.channels.remove(&channel);
            if let Some(handle) = handle {
                tokio::spawn(follow(handle));
            }
            Ok(())
        } else if console::wants_stdin(&command) {
            self.channels.insert(channel, Chan::Exec { command, stdin: Vec::new() });
            Ok(())
        } else {
            self.finish_exec(channel, &command, &[], session)
        }
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let mode = self.mode;
        match self.channels.get_mut(&channel) {
            Some(Chan::Exec { stdin, .. }) => {
                if stdin.len() + data.len() > MAX_STDIN {
                    self.channels.remove(&channel);
                    session.data(channel, b"stdin too large\n".to_vec())?;
                    session.exit_status_request(channel, 1)?;
                    session.close(channel)?;
                } else {
                    stdin.extend_from_slice(data);
                }
            }
            Some(Chan::Shell { line, escape }) => {
                if !shell_input(mode, line, escape, data, channel, session)? {
                    self.channels.remove(&channel);
                    session.exit_status_request(channel, 0)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn subsystem_request(&mut self, channel: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let handle = self.unclaimed.remove(&channel);
        match (name, handle) {
            ("sftp", Some(handle)) => {
                self.channels.remove(&channel);
                session.channel_success(channel)?;
                log!("ssh: sftp session");
                russh_sftp::server::run(handle.into_stream(), sftp::Session::default()).await;
            }
            _ => {
                log!("ssh: unknown subsystem {name:?}");
                session.channel_failure(channel)?;
            }
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        if let Some(Chan::Exec { command, stdin }) = self.channels.remove(&channel) {
            self.finish_exec(channel, &command, &stdin, session)?;
        }
        Ok(())
    }
}
